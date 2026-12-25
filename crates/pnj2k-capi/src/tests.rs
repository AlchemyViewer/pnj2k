//! Every entry point, called as C calls it: good arguments, NULL pointers,
//! wrong struct sizes, short buffers, and panics caught at the boundary.

use std::ffi::{CStr, c_void};
use std::ptr::{self, null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::*;

/// A switch that makes the next entry point on this thread panic inside
/// its guard; and one that makes the next decode on a pool panic in the
/// middle of its work.
pub(crate) mod hook {
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static INSIDE: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn arm() {
        ARMED.set(true);
    }

    pub(crate) fn fire() {
        assert!(!ARMED.replace(false), "the test hook's panic");
    }

    /// Disarms the switch, saying whether it was still armed: whether no
    /// entry point ran a guard since `arm`.
    pub(crate) fn disarm() -> bool {
        ARMED.replace(false)
    }

    /// Makes the next decode on this thread that spreads over a pool's
    /// threads panic where the library hands the pool its first jobs, its
    /// work begun.
    pub(crate) fn arm_inside() {
        INSIDE.set(true);
    }

    pub(crate) fn fire_inside() {
        assert!(
            !INSIDE.replace(false),
            "the test hook's panic inside a decode"
        );
    }
}

#[path = "../ctest/tiny.rs"]
mod tiny;

/// A tiny codestream, an 8x8 mid-grey image with `components` components:
/// empty packets, one layer, one level, and a comment, "pnj2k", registered
/// as text.
fn sample(components: u16) -> Vec<u8> {
    tiny::tiny_codestream(components, Some(b"pnj2k"))
}

fn info() -> pnj2k_info {
    pnj2k_info {
        struct_size: size_of::<pnj2k_info>(),
        ..Default::default()
    }
}

fn params() -> pnj2k_decode_params {
    pnj2k_decode_params {
        struct_size: size_of::<pnj2k_decode_params>(),
        parse: null(),
        cancel: null(),
        reduce: 0,
        first_component: 0,
        component_count: 0,
        format: 0,
        flags: 0,
        layers: 0,
        region_x: 0,
        region_y: 0,
        region_width: 0,
        region_height: 0,
        threads: 0,
        reserved: 0,
        pool: null(),
    }
}

fn parse_params() -> pnj2k_parse_params {
    pnj2k_parse_params {
        struct_size: size_of::<pnj2k_parse_params>(),
        max_area: 0,
        max_code_blocks: 0,
        max_decoded_bytes: 0,
        mode: 0,
        max_width: 0,
        max_height: 0,
        max_components: 0,
        max_tiles: 0,
        max_progression_volumes: 0,
        max_layout_bytes: 0,
    }
}

fn image(buf: &mut [u8]) -> pnj2k_image {
    pnj2k_image {
        struct_size: size_of::<pnj2k_image>(),
        pixels: buf.as_mut_ptr(),
        size: buf.len(),
        stride: 0,
        width: 0,
        height: 0,
        format: 0,
        reserved: 0,
        release: None,
        release_user: null_mut(),
        capacity: 0,
    }
}

fn owned_image() -> pnj2k_image {
    pnj2k_image {
        pixels: null_mut(),
        size: 0,
        ..image(&mut [])
    }
}

fn reach() -> pnj2k_reach {
    pnj2k_reach {
        struct_size: size_of::<pnj2k_reach>(),
        levels: 0,
        complete: false,
        first: 0,
        layers: [0; PNJ2K_REACH_LEVELS],
    }
}

fn warning() -> pnj2k_warning {
    pnj2k_warning {
        struct_size: size_of::<pnj2k_warning>(),
        message: null(),
        offset: 0,
        kind: 0,
        code: 0,
        tile: 0,
        reserved: 0,
    }
}

fn plane() -> pnj2k_plane {
    pnj2k_plane {
        struct_size: size_of::<pnj2k_plane>(),
        samples: null(),
        stride: 0,
        width: 0,
        height: 0,
        x0: 0,
        y0: 0,
        precision: 0,
        sample_type: 0,
        is_signed: false,
        reserved: [0; 7],
    }
}

fn component() -> pnj2k_component {
    pnj2k_component {
        struct_size: size_of::<pnj2k_component>(),
        precision: 0,
        dx: 0,
        dy: 0,
        is_signed: false,
        reserved: [0; 3],
    }
}

fn comment() -> pnj2k_comment {
    pnj2k_comment {
        struct_size: size_of::<pnj2k_comment>(),
        data: null(),
        len: 0,
        registration: 0,
        reserved: 0,
    }
}

/// A decoder freed when the test ends.
struct Dec(*mut pnj2k_decoder);

impl Dec {
    fn new() -> Self {
        // SAFETY: NULL asks for the system allocator.
        Self(unsafe { pnj2k_decoder_new(null()) })
    }

    /// The decoder itself, for what the C API does not show. The test fails
    /// here if `pnj2k_decoder_new` gave NULL.
    fn state(&self) -> &pnj2k_decoder {
        // SAFETY: NULL, or a decoder live until the guard drops.
        unsafe { self.0.as_ref() }.expect("a decoder")
    }

    fn error(&self) -> String {
        // SAFETY: a live decoder; the string is read before the next call.
        unsafe { CStr::from_ptr(pnj2k_decoder_last_error(self.0)) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Dec {
    fn drop(&mut self) {
        // SAFETY: made by `pnj2k_decoder_new`, freed once.
        unsafe { pnj2k_decoder_free(self.0) };
    }
}

/// A codestream freed when the test ends.
struct Cs(*mut pnj2k_codestream);

impl Cs {
    fn parse(dec: &Dec, data: &[u8]) -> Self {
        let mut cs = null_mut();
        // SAFETY: valid decoder, data and out pointer.
        let s = unsafe {
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), null(), &raw mut cs)
        };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        Self(cs)
    }
}

impl Drop for Cs {
    fn drop(&mut self) {
        // SAFETY: made by `pnj2k_codestream_parse`, freed once.
        unsafe { pnj2k_codestream_free(self.0) };
    }
}

/// A stream freed when the test ends.
struct Streamed(*mut pnj2k_stream);

impl Streamed {
    fn new(params: *const pnj2k_parse_params) -> Self {
        // SAFETY: the tests pass NULL or valid parameters.
        let stream = unsafe { pnj2k_stream_new(params) };
        assert!(!stream.is_null());
        Self(stream)
    }

    fn update(&self, dec: &Dec, data: &[u8]) -> pnj2k_status {
        // SAFETY: valid decoder, stream and data.
        unsafe { pnj2k_stream_update(dec.0, self.0, data.as_ptr(), data.len()) }
    }

    /// The state, the bytes parsed, and whether there is a codestream.
    fn at(&self) -> (u32, usize, bool) {
        // SAFETY: a live stream.
        unsafe {
            (
                pnj2k_stream_get_state(self.0),
                pnj2k_stream_parsed_len(self.0),
                !pnj2k_stream_codestream(self.0).is_null(),
            )
        }
    }
}

impl Drop for Streamed {
    fn drop(&mut self) {
        // SAFETY: made by `pnj2k_stream_new`, freed once.
        unsafe { pnj2k_stream_free(self.0) };
    }
}

/// An allocator that counts what it gives and takes back, and keeps each
/// allocation's size, so that a free given another size is recorded, not
/// passed on.
#[derive(Default)]
struct Counting {
    allocs: AtomicUsize,
    frees: AtomicUsize,
    /// The bytes allocated less the sizes frees were given.
    live: AtomicUsize,
    /// Each live allocation's address and size.
    sizes: Mutex<Vec<(usize, usize)>>,
    /// The allocated and given sizes of each free given a size other than
    /// its allocation's.
    mismatches: Mutex<Vec<(usize, usize)>>,
    /// Fail every allocation.
    refuse: bool,
}

unsafe extern "C" fn counting_alloc(user: *mut c_void, size: usize, align: usize) -> *mut c_void {
    // SAFETY: the tests pass a `Counting` that outlives the decoder.
    let c = unsafe { &*user.cast::<Counting>() };
    if c.refuse {
        return null_mut();
    }
    assert_eq!(align, PNJ2K_ALIGNMENT);
    c.allocs.fetch_add(1, Ordering::Relaxed);
    c.live.fetch_add(size, Ordering::Relaxed);
    let layout = std::alloc::Layout::from_size_align(size, align).unwrap();
    // SAFETY: the decoder never asks for 0 bytes.
    let p = unsafe { std::alloc::alloc(layout) };
    c.sizes.lock().unwrap().push((p as usize, size));
    p.cast()
}

unsafe extern "C" fn counting_free(user: *mut c_void, ptr: *mut c_void, size: usize, align: usize) {
    // SAFETY: as in `counting_alloc`.
    let c = unsafe { &*user.cast::<Counting>() };
    c.frees.fetch_add(1, Ordering::Relaxed);
    c.live.fetch_sub(size, Ordering::Relaxed);
    let real = {
        let mut sizes = c.sizes.lock().unwrap();
        let at = sizes.iter().position(|&(p, _)| p == ptr as usize);
        sizes
            .swap_remove(at.expect("a pointer this allocator gave"))
            .1
    };
    if real != size {
        c.mismatches.lock().unwrap().push((real, size));
    }
    let layout = std::alloc::Layout::from_size_align(real, align).unwrap();
    // SAFETY: `counting_alloc` gave `ptr` for this layout.
    unsafe { std::alloc::dealloc(ptr.cast(), layout) };
}

fn allocator(c: &Counting) -> pnj2k_allocator {
    pnj2k_allocator {
        struct_size: size_of::<pnj2k_allocator>(),
        allocate: Some(counting_alloc),
        deallocate: Some(counting_free),
        user: ptr::from_ref(c).cast_mut().cast(),
    }
}

#[test]
fn header_defines_the_abi_version() {
    let header = include_str!("../include/pnj2k.h");
    let define = format!("#define PNJ2K_ABI_VERSION {PNJ2K_ABI_VERSION}\n");
    assert!(header.contains(&define), "run `cargo xtask header`");
}

/// Statuses are `uint32_t` with named constants, never an enumeration, so
/// that a C++ program holds no value outside an enumeration's range.
#[test]
fn statuses_are_uint32_t() {
    let header = include_str!("../include/pnj2k.h");
    assert!(header.contains("typedef uint32_t pnj2k_status;"));
    assert!(!header.contains("enum pnj2k_status"));
    assert!(header.contains("#define PNJ2K_OK 0\n"));
    assert!(header.contains("#define PNJ2K_INTERNAL 13\n"));
    assert!(header.contains("#define PNJ2K_INVALID_IMAGE 14\n"));
    assert!(header.contains("pnj2k_status pnj2k_decode("));
}

/// Memory the system refuses the library gives the status memory the
/// caller's allocator refuses does.
#[test]
fn refused_memory_is_out_of_memory() {
    let fail = crate::ffi::Fail::from(pnj2k::Error::OutOfMemory);
    assert_eq!(fail.status(), PNJ2K_OUT_OF_MEMORY);
    assert_eq!(fail.message(), "the system refused memory");
}

#[test]
fn version_is_the_crate_version() {
    // SAFETY: a static string.
    let v = unsafe { CStr::from_ptr(pnj2k_version()) };
    assert_eq!(v.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn version_string_is_the_name_and_version() {
    // SAFETY: a static string.
    let v = unsafe { CStr::from_ptr(pnj2k_version_string()) };
    let want = format!("ParanoidJ2K {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(v.to_str().unwrap(), want);
}

#[test]
fn every_status_has_a_message() {
    for s in 0..=PNJ2K_INVALID_IMAGE {
        // SAFETY: a static string.
        let m = unsafe { CStr::from_ptr(pnj2k_status_message(s)) };
        assert_ne!(m.to_str().unwrap(), "unknown status", "{s}");
    }
    // SAFETY: a static string.
    let m = unsafe { CStr::from_ptr(pnj2k_status_message(99)) };
    assert_eq!(m.to_str().unwrap(), "unknown status");
}

#[test]
fn probe_reads_the_main_header() {
    let data = sample(3);
    let mut i = info();
    // SAFETY: valid data and info.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &raw mut i) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!((i.width, i.height, i.components, i.precision), (8, 8, 3, 8));
    assert_eq!((i.levels, i.max_reduce, i.layers), (1, 1, 1));
    assert_eq!(
        i.progression,
        pnj2k_progression::PNJ2K_PROGRESSION_LRCP as u32
    );
    assert!(i.reversible && !i.is_signed && !i.jp2 && !i.ht);
    assert_eq!(i.struct_size, size_of::<pnj2k_info>());
}

#[test]
fn probe_refuses_bad_arguments_and_data() {
    let data = sample(1);
    let mut i = info();
    // SAFETY: each call passes a NULL or a valid pointer.
    unsafe {
        assert_eq!(pnj2k_probe(null(), 4, &raw mut i), PNJ2K_INVALID_ARGUMENT);
        assert_eq!(
            pnj2k_probe(data.as_ptr(), data.len(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_probe(null(), 0, &raw mut i), PNJ2K_TRUNCATED);
        assert_eq!(
            pnj2k_probe(b"GIF89a".as_ptr(), 6, &raw mut i),
            PNJ2K_NOT_JPEG2000
        );
        assert_eq!(pnj2k_probe(data.as_ptr(), 20, &raw mut i), PNJ2K_TRUNCATED);
        let mut empty = data.clone();
        empty[8..12].fill(0);
        assert_eq!(
            pnj2k_probe(empty.as_ptr(), empty.len(), &raw mut i),
            PNJ2K_INVALID_DATA
        );
        assert_eq!(pnj2k_probe(data.as_ptr(), 2, &raw mut i), PNJ2K_TRUNCATED);
    }
}

#[test]
fn probe_with_limits_takes_a_parses_limits() {
    let data = sample(1);
    let (ptr, len) = (data.as_ptr(), data.len());
    let mut i = info();
    let mut pp = parse_params();
    // SAFETY: valid data and info, and params valid or NULL.
    unsafe {
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, null(), &raw mut i),
            PNJ2K_OK
        );
        assert_eq!((i.width, i.height, i.components), (8, 8, 1));
        pp.max_width = 7;
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, &raw const pp, &raw mut i),
            PNJ2K_LIMIT_EXCEEDED
        );
        pp.max_width = 8;
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, &raw const pp, &raw mut i),
            PNJ2K_OK
        );
        // The mode is checked, and a strict one changes nothing.
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, &raw const pp, &raw mut i),
            PNJ2K_OK
        );
        pp.mode = 7;
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, &raw const pp, &raw mut i),
            PNJ2K_INVALID_ARGUMENT
        );
        pp = parse_params();
        pp.struct_size = 8;
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, &raw const pp, &raw mut i),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_probe_with_limits(ptr, len, null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
    }
}

/// A `struct_size` the library does not take is refused with a message
/// that names the struct and the sizes it takes: from its first ABI's
/// size to 4096, its own header's among them.
#[test]
fn a_wrong_struct_size_names_the_sizes_taken() {
    let data = sample(1);
    let dec = Dec::new();
    let mut p = params();
    p.struct_size = 64;
    let mut buf = vec![0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: a live decoder, readable data, params whose size is refused
    // before anything past it is read, and an image over `buf`.
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert_eq!(
        dec.error(),
        format!(
            "pnj2k_decode_params.struct_size is 64, not a sizeof(pnj2k_decode_params) this \
             library takes: 72 to 4096, and {} in its own header",
            size_of::<pnj2k_decode_params>()
        )
    );
}

#[test]
#[expect(
    clippy::items_after_statements,
    reason = "each newer struct stands beside the case it is for"
)]
fn struct_sizes_are_checked() {
    let data = sample(1);
    let mut i = info();
    i.struct_size = 8;
    // SAFETY: the struct holds more than the size it claims.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &raw mut i) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    i.struct_size = 1 << 20;
    // SAFETY: as above; the size is refused before anything past it is read.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &raw mut i) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);

    // A newer header's larger struct: what this library knows is written,
    // the rest zeroed, the caller's size kept.
    #[repr(C)]
    struct Newer {
        info: pnj2k_info,
        later: [u64; 2],
    }
    let mut n = Newer {
        info: info(),
        later: [!0, !0],
    };
    n.info.struct_size = size_of::<Newer>();
    // SAFETY: the struct holds the size it claims, and the pointer is the
    // whole struct's, as a C caller's is, not its first field's.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), (&raw mut n).cast()) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!((n.info.width, n.later), (8, [0, 0]));
    assert_eq!(n.info.struct_size, size_of::<Newer>());
    // A size no header declares, which is not a multiple of the struct's
    // alignment: refused, and nothing written.
    n.info.struct_size = size_of::<pnj2k_info>() + 4;
    n.info.width = 0;
    // SAFETY: the struct holds more than the size it claims.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), (&raw mut n).cast()) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert_eq!(n.info.width, 0);

    // An input struct from a newer header: taken where the fields this
    // library does not know are zero, refused otherwise.
    #[repr(C)]
    struct NewerParams {
        params: pnj2k_decode_params,
        later: u64,
    }
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut p = NewerParams {
        params: params(),
        later: 0,
    };
    p.params.struct_size = size_of::<NewerParams>();
    // SAFETY: valid decoder, data, params (the whole struct's pointer) and
    // image.
    let s = unsafe {
        pnj2k_decode(
            dec.0,
            data.as_ptr(),
            data.len(),
            (&raw const p).cast(),
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    p.later = 1;
    // SAFETY: as above.
    let s = unsafe {
        pnj2k_decode(
            dec.0,
            data.as_ptr(),
            data.len(),
            (&raw const p).cast(),
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(dec.error().contains("does not have"), "{}", dec.error());
}

/// The size of what `_` points to.
fn pointee_size<T>(_: *const T) -> usize {
    size_of::<T>()
}

/// Checks a struct's layout: its size, the smallest `struct_size` the
/// library takes, and each field's offset, the fields following one another
/// with no byte between them or after the last.
macro_rules! layout {
    ($t:ident, size $size:literal, min $min:literal, { $($f:ident: $off:literal),* $(,)? }) => {{
        let value = std::mem::MaybeUninit::<$t>::uninit();
        let base = value.as_ptr();
        let mut end = 0;
        $(
            assert_eq!(std::mem::offset_of!($t, $f), $off, concat!(stringify!($t), ".", stringify!($f)));
            assert_eq!(end, $off, concat!("a gap before ", stringify!($t), ".", stringify!($f)));
            // SAFETY: the field's address, computed from the struct's
            // without reading it.
            end = $off + pointee_size(unsafe { &raw const (*base).$f });
        )*
        assert_eq!(end, $size, concat!("a gap at the end of ", stringify!($t)));
        assert_eq!(size_of::<$t>(), $size, stringify!($t));
        assert_eq!(<$t as crate::ffi::Versioned>::MIN_SIZE, $min, stringify!($t));
    }};
}

/// Every struct's size and every field's offset, as the header's C has
/// them: the ABI, which a change to any of them breaks. A struct that grows
/// keeps its `min`, the size programs built against this ABI pass.
#[test]
fn struct_layouts_are_the_abi() {
    layout!(pnj2k_allocator, size 32, min 32, {
        struct_size: 0, allocate: 8, deallocate: 16, user: 24,
    });
    layout!(pnj2k_parse_params, size 64, min 64, {
        struct_size: 0, max_area: 8, max_code_blocks: 16, max_decoded_bytes: 24, mode: 32,
        max_width: 36, max_height: 40, max_components: 44, max_tiles: 48,
        max_progression_volumes: 52, max_layout_bytes: 56,
    });
    layout!(pnj2k_decode_params, size 80, min 72, {
        struct_size: 0, parse: 8, cancel: 16, reduce: 24, first_component: 28,
        component_count: 32, format: 36, flags: 40, layers: 44, region_x: 48, region_y: 52,
        region_width: 56, region_height: 60, threads: 64, reserved: 68,
        pool: 72,
    });
    layout!(pnj2k_info, size 80, min 80, {
        struct_size: 0, width: 8, height: 12, x_offset: 16, y_offset: 20, components: 24,
        precision: 28, tile_width: 32, tile_height: 36, tiles: 40, levels: 44, max_reduce: 48,
        layers: 52, progression: 56, code_block_width: 60, code_block_height: 64, profile: 68,
        is_signed: 72, subsampled: 73, reversible: 74, colour_transform: 75, jp2: 76,
        ht: 77, reserved: 78,
    });
    layout!(pnj2k_image, size 72, min 72, {
        struct_size: 0, pixels: 8, size: 16, stride: 24, width: 32, height: 36, format: 40,
        reserved: 44, release: 48, release_user: 56, capacity: 64,
    });
    layout!(pnj2k_reach, size 80, min 80, {
        struct_size: 0, levels: 8, complete: 12, first: 13, layers: 14,
    });
    layout!(pnj2k_warning, size 40, min 40, {
        struct_size: 0, message: 8, offset: 16, kind: 24, code: 28, tile: 32, reserved: 36,
    });
    layout!(pnj2k_plane, size 56, min 56, {
        struct_size: 0, samples: 8, stride: 16, width: 24, height: 28, x0: 32, y0: 36,
        precision: 40, sample_type: 44, is_signed: 48, reserved: 49,
    });
    layout!(pnj2k_comment, size 32, min 32, {
        struct_size: 0, data: 8, len: 16, registration: 24, reserved: 28,
    });
    layout!(pnj2k_component, size 24, min 24, {
        struct_size: 0, precision: 8, dx: 12, dy: 16, is_signed: 20, reserved: 21,
    });
    layout!(pnj2k_encode_params, size 80, min 48, {
        struct_size: 0, comment: 8, flags: 16, content: 20, weighting: 24,
        pixels_per_degree: 28, resize_width: 32, resize_height: 36, rate: 40, quality_cap: 44,
        preset: 48, threads: 52, codestream: 56, jp2: 64, pool: 72,
    });
    layout!(pnj2k_source, size 48, min 48, {
        struct_size: 0, pixels: 8, size: 16, stride: 24, width: 32, height: 36, channels: 40,
        bits: 44,
    });
    layout!(pnj2k_buffer, size 48, min 48, {
        struct_size: 0, data: 8, len: 16, capacity: 24, release: 32, release_user: 40,
    });
    layout!(pnj2k_layer, size 24, min 24, {
        struct_size: 0, kind: 8, reserved: 12, value: 16,
    });
    layout!(pnj2k_progression_change, size 32, min 32, {
        struct_size: 0, progression: 8, resolution_start: 12, resolution_end: 16,
        component_start: 20, component_end: 24, layer_end: 28,
    });
    layout!(pnj2k_component_params, size 72, min 72, {
        struct_size: 0, fields: 8, component: 16, levels: 20, reversible: 24, block_width: 28,
        block_height: 32, block_style: 36, quantisation_style: 40, guard_bits: 44, step: 48,
        precincts: 56, precinct_count: 64,
    });
    layout!(pnj2k_roi, size 56, min 56, {
        struct_size: 0, rects: 8, rect_count: 16, mask: 24, mask_width: 32, mask_height: 36,
        components: 40, component_count: 48,
    });
    layout!(pnj2k_codestream_params, size 216, min 192, {
        struct_size: 0, fields: 8, tile_width: 16, tile_height: 20, tile_x0: 24, tile_y0: 28,
        tile_parts: 32, tile_allocation: 36, levels: 40, colour_transform: 44, block_width: 48,
        block_height: 52, block_style: 56, progression: 60, quantisation_style: 64,
        guard_bits: 68, markers: 72, profile: 76, step: 80, precincts: 88, precinct_count: 96,
        progression_changes: 104, progression_change_count: 112, layers: 120, layer_count: 128,
        components: 136, component_count: 144, roi: 152, comments: 160, comment_count: 168,
        registration: 176, registration_count: 184, ht_sets: 192, drop_opaque_alpha: 196,
        weighting_strength: 200, alpha_weight: 208,
    });
    layout!(pnj2k_channel_mapping, size 16, min 16, {
        struct_size: 0, component: 8, palette_column: 12,
    });
    layout!(pnj2k_channel_definition, size 24, min 24, {
        struct_size: 0, channel: 8, kind: 12, association: 16, reserved: 20,
    });
    layout!(pnj2k_resolution, size 32, min 32, {
        struct_size: 0, vertical_numerator: 8, vertical_denominator: 12, vertical_exponent: 16,
        horizontal_numerator: 20, horizontal_denominator: 24, horizontal_exponent: 28,
    });
    layout!(pnj2k_jp2_params, size 112, min 112, {
        struct_size: 0, flags: 8, enumerated: 12, icc: 16, icc_len: 24, palette_columns: 32,
        palette_column_count: 40, palette_values: 48, palette_value_count: 56, mapping: 64,
        mapping_count: 72, channels: 80, channel_count: 88, capture_resolution: 96,
        display_resolution: 104,
    });
    layout!(pnj2k_component_source, size 64, min 64, {
        struct_size: 0, samples: 8, size: 16, stride: 24, sample_type: 32, width: 36,
        height: 40, precision: 44, is_signed: 48, dx: 52, dy: 56, reserved: 60,
    });
    layout!(pnj2k_components, size 40, min 40, {
        struct_size: 0, width: 8, height: 12, x0: 16, y0: 20, components: 24, count: 32,
    });
    layout!(pnj2k_transcode_params, size 32, min 32, {
        struct_size: 0, layers: 8, magnitude_bound: 12, threads: 16, reserved: 20, pool: 24,
    });
    layout!(pnj2k_transcode_report, size 64, min 64, {
        struct_size: 0, code_blocks: 8, passes_dropped: 16, code_blocks_dropping: 24,
        extra_ht_sets: 32, code_blocks_inexact: 40, layers_held: 48, layers: 52,
        magnitude_bound: 56, repairs: 60,
    });
}

/// Writes `value` into the four bytes `offset` bytes into `*target`.
///
/// # Safety
///
/// The four bytes lie inside `*target`.
unsafe fn poke<T>(target: &mut T, offset: usize, value: u32) {
    // SAFETY: as this function's contract.
    unsafe {
        ptr::from_mut(target)
            .cast::<u8>()
            .add(offset)
            .cast::<u32>()
            .write_unaligned(value);
    }
}

/// Every struct's bytes are fields: what padding would hold is a reserved
/// field, which a call refuses where the caller set it and writes zero
/// where it fills it, so that a later field there is seen by the
/// `struct_size` of a newer header.
#[test]
fn reserved_fields_are_refused_set_and_written_zero() {
    let data = sample(1);
    let dec = Dec::new();
    // The image's four bytes after `format`.
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: bytes 44 to 48 of the struct.
    unsafe { poke(&mut img, 44, 1) };
    // SAFETY: valid decoder, data and image.
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    // The decode parameters' last four bytes.
    let mut dp = params();
    dp.reserved = 1;
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, data, params and image.
    let s = unsafe {
        pnj2k_decode(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const dp,
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(dec.error().contains("reserved"), "{}", dec.error());
    // The encode parameters' four bytes after `preset` were reserved until
    // they were `threads`: any value there is a number of threads.
    let px = [0u8; 64];
    let src = source(&px, 8, 8, 1);
    let mut ep = encode_params();
    // SAFETY: bytes 52 to 56 of the struct.
    unsafe { poke(&mut ep, 52, 1) };
    assert_eq!(ep.threads, 1);
    encoded(&src, &ep).unwrap();

    // Filled structs have their reserved bytes written zero.
    let mut i = info();
    // SAFETY: bytes 76 to 80 of an 80-byte struct; bytes 76 and 77 are
    // `jp2` and `ht`, which the probe writes.
    unsafe { poke(&mut i, 76, 0xAAAA_AA00) };
    // SAFETY: valid data and info.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &raw mut i) };
    assert_eq!(s, PNJ2K_OK);
    // SAFETY: the info's bytes, as plain memory.
    let bytes =
        unsafe { std::slice::from_raw_parts(ptr::from_ref(&i).cast::<u8>(), size_of_val(&i)) };
    assert_eq!(bytes[77..], [0, 0, 0]);
}

#[test]
fn decoders_take_a_valid_allocator_or_none() {
    let c = Counting::default();
    let mut a = allocator(&c);
    // SAFETY: each allocator is valid or malformed in a way that is checked.
    unsafe {
        let d = pnj2k_decoder_new(&raw const a);
        assert!(!d.is_null());
        pnj2k_decoder_free(d);
        a.deallocate = None;
        assert!(pnj2k_decoder_new(&raw const a).is_null());
        a = allocator(&c);
        a.struct_size = 4;
        assert!(pnj2k_decoder_new(&raw const a).is_null());
        pnj2k_decoder_free(null_mut());
    }
}

#[test]
fn decodes_into_the_callers_buffer() {
    let data = sample(1);
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, data and image; NULL params.
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img) };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert!(buf.iter().all(|&v| v == 128));
    assert_eq!((img.width, img.height, img.stride), (8, 8, 8));
    assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_GRAY8 as u32);
    assert!(img.release.is_none());
    assert_eq!(dec.error(), "");
}

#[test]
fn decodes_with_discard_components_format_flip_and_stride() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    // Discard 1, components 1 and 2 as grey and alpha, rows 5 bytes apart
    // with the last first.
    let mut p = params();
    p.reduce = 1;
    p.first_component = 1;
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY_ALPHA8 as u32;
    p.flags = PNJ2K_FLIP_ROWS;
    let mut buf = [7u8; 3 * 10 + 4 * 2];
    let mut img = image(&mut buf);
    img.stride = 10;
    // SAFETY: valid decoder, codestream, data, params and image.
    let s = unsafe {
        pnj2k_codestream_decode(
            dec.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert_eq!((img.width, img.height, img.stride), (4, 4, 10));
    for (i, v) in buf.iter().enumerate() {
        let in_row = i % 10 < 8;
        assert_eq!(*v, if in_row { 128 } else { 7 }, "byte {i}");
    }

    // 16 bits per channel.
    p = params();
    p.component_count = 1;
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY16 as u32;
    let mut wide = [0u16; 64];
    let mut img = image(bytemuck(&mut wide));
    // SAFETY: as above; the buffer is aligned to 2.
    let s = unsafe {
        pnj2k_codestream_decode(
            dec.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert!(wide.iter().all(|&v| v == 128 * 257));
}

/// RGBA8 of one to three components: grey put into red, green and blue,
/// and alpha 255 where there is none.
#[test]
fn one_to_three_components_decode_as_rgba8() {
    for (components, alpha) in [(1, 255), (2, 128), (3, 255)] {
        let data = sample(components);
        let dec = Dec::new();
        let mut p = params();
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_RGBA8 as u32;
        let mut buf = [7u8; 8 * 8 * 4];
        let mut img = image(&mut buf);
        // SAFETY: valid decoder, data, params and image.
        let s =
            unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img) };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.width, img.height, img.stride), (8, 8, 32));
        assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGBA8 as u32);
        for px in buf.as_chunks::<4>().0 {
            assert_eq!(*px, [128, 128, 128, alpha], "{components} components");
        }
    }
}

fn bytemuck(v: &mut [u16]) -> &mut [u8] {
    // SAFETY: the bytes of the same memory; u8 has no alignment.
    unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast(), size_of_val(v)) }
}

#[test]
fn short_buffers_and_strides_are_refused() {
    let data = sample(1);
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf[..63]);
    // SAFETY: valid pointers throughout.
    unsafe {
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_BUFFER_TOO_SMALL);
        assert!(dec.error().contains("63"), "{}", dec.error());
        let mut img = image(&mut buf);
        img.stride = 7;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_BUFFER_TOO_SMALL);
        let mut p = params();
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY16 as u32;
        let mut img = image(&mut buf);
        img.stride = 17;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        let mut img = image(&mut buf[1..]);
        img.stride = 16;
        img.size = 63;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert!(s == PNJ2K_INVALID_ARGUMENT || s == PNJ2K_BUFFER_TOO_SMALL);
    }
}

#[test]
fn regions_decode_part_of_the_image() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let mut p = params();
    (p.region_x, p.region_y, p.region_width, p.region_height) = (2, 1, 3, 4);
    let mut info = owned_image();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, codestream, data, params and images.
    unsafe {
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut info);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((info.width, info.height, info.size), (3, 4, 36));
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    };
    assert_eq!((img.width, img.height, img.stride), (3, 4, 9));
    assert!(buf[..36].iter().all(|&v| v == 128));
    let call = |p: &pnj2k_decode_params| {
        let mut buf = [0u8; 256];
        let mut img = image(&mut buf);
        // SAFETY: valid decoder, data, params and image.
        unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), p, &raw mut img) }
    };
    // Past the image's edge it is clipped; outside it, or with no height,
    // it is refused.
    (p.region_x, p.region_y, p.region_width, p.region_height) = (6, 6, 100, 100);
    assert_eq!(call(&p), PNJ2K_OK);
    p.region_x = 8;
    assert_eq!(call(&p), PNJ2K_INVALID_REQUEST);
    (p.region_x, p.region_height) = (0, 0);
    assert_eq!(call(&p), PNJ2K_INVALID_REQUEST);
}

#[test]
fn bad_requests_are_refused() {
    let data = sample(3);
    let dec = Dec::new();
    let mut buf = [0u8; 256];
    let call = |p: &pnj2k_decode_params, buf: &mut [u8]| {
        let mut img = image(buf);
        // SAFETY: valid decoder, data, params and image.
        unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), p, &raw mut img) }
    };
    let mut p = params();
    p.flags = 64;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_ARGUMENT);
    p = params();
    p.format = 9;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_ARGUMENT);
    p = params();
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_RGBA16 as u32;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY_ALPHA8 as u32;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p = params();
    p.first_component = 3;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p.first_component = 70_000;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p = params();
    p.reduce = 2;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p.reduce = 300;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_REQUEST);
    p = params();
    p.layers = 70_000;
    assert_eq!(call(&p, &mut buf), PNJ2K_OK);

    // Pixels that overlap the data.
    let mut copy = data.clone();
    copy.extend_from_slice(&[0; 256]);
    let mut img = image(&mut copy);
    // SAFETY: the decode refuses before it writes.
    let s = unsafe { pnj2k_decode(dec.0, copy.as_ptr(), data.len(), null(), &raw mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
}

/// Every entry point that takes a pointer, given NULL: refused where the
/// pointer must be valid, ignored by a free, and taken where the header
/// gives NULL a meaning. (`every_function_the_header_declares_is_tested`
/// holds the list to the header.)
#[test]
fn null_pointers_are_refused() {
    let data = sample(1);
    let (p, n) = (data.as_ptr(), data.len());
    let dec = Dec::new();
    let parsed = Cs::parse(&dec, &data);
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut cs = null_mut();
    let mut planes = null_mut();
    let mut r = reach();
    let px = gradient(8, 8, false);
    let src = source(&px, 8, 8, 3);
    let enc = Enc::new();
    let mut out = buffer();
    // SAFETY: every call passes NULL where it is checked.
    unsafe {
        assert_eq!(pnj2k_probe(null(), n, &mut info()), PNJ2K_INVALID_ARGUMENT);
        assert_eq!(pnj2k_probe(p, n, null_mut()), PNJ2K_INVALID_ARGUMENT);
        assert_eq!(
            pnj2k_probe_with_limits(p, n, null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_parse_main_header(null_mut(), p, n, null(), &raw mut cs),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(cs.is_null());
        assert_eq!(
            pnj2k_codestream_parse_main_header(dec.0, p, n, null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_component(null(), 0, &mut component()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_component(parsed.0, 0, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_comment(null(), 0, &mut comment()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_comment(parsed.0, 0, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decode(null_mut(), data.as_ptr(), data.len(), null(), &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decode(dec.0, null(), 10, null(), &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(dec.error().contains("NULL"), "{}", dec.error());
        assert_eq!(
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_parse(null_mut(), data.as_ptr(), data.len(), null(), &raw mut cs),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_decode(
                dec.0,
                null(),
                data.as_ptr(),
                data.len(),
                null(),
                &raw mut img
            ),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_decode_planes(
                dec.0,
                null(),
                data.as_ptr(),
                data.len(),
                null(),
                &raw mut planes
            ),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(planes.is_null());
        assert_eq!(
            pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_info(null(), &mut info()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_reach(dec.0, null(), data.as_ptr(), data.len(), &raw mut r),
            PNJ2K_INVALID_ARGUMENT
        );
        let (p, n) = (data.as_ptr(), data.len());
        assert_eq!(
            pnj2k_codestream_layer_ends(dec.0, null(), p, n, null_mut(), 0, &mut 0),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_layer_ends(null_mut(), null(), p, n, null_mut(), 0, &mut 0),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_extend(dec.0, null_mut(), data.as_ptr(), data.len()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, null_mut(), data.as_ptr(), data.len()),
            PNJ2K_INVALID_ARGUMENT
        );
        let valid_cs = Cs::parse(&dec, &data);
        assert_eq!(
            pnj2k_codestream_parse_again(null_mut(), valid_cs.0, data.as_ptr(), data.len()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, valid_cs.0, null(), 10),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_image_info(dec.0, null(), null(), &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_codestream_comment_count(null()), 0);
        assert_eq!(pnj2k_codestream_reduce_for(null(), 1, 1), 0);
        assert_eq!(
            pnj2k_stream_update(dec.0, null_mut(), p, n),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(dec.error().contains("NULL"), "{}", dec.error());
        // NULL parameters are the defaults.
        let stream = Streamed(pnj2k_stream_new(null()));
        assert_eq!(
            pnj2k_stream_update(null_mut(), stream.0, p, n),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_stream_update(dec.0, stream.0, null(), n),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_stream_get_state(null()), 0);
        assert_eq!(pnj2k_stream_parsed_len(null()), 0);
        assert!(pnj2k_stream_codestream(null()).is_null());
        pnj2k_stream_reset(null_mut());
        pnj2k_stream_free(null_mut());
        assert_eq!(pnj2k_planes_count(null()), 0);
        assert_eq!(
            pnj2k_planes_get(null(), 0, &mut plane()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_decoder_warning_count(null()), 0);
        assert_eq!(
            pnj2k_decoder_warning(null(), 0, &mut warning()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decoder_reach(null(), &raw mut r),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(!pnj2k_decoder_last_error(null()).is_null());
        assert_eq!(
            pnj2k_encode(null_mut(), &raw const src, null(), &raw mut out),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_encode_components(enc.0, null(), null(), &raw mut out),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_resize(enc.0, null(), 4, 4, 0, &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(out.data.is_null());
        assert!(!pnj2k_encoder_last_error(null()).is_null());
        assert_eq!(pnj2k_pool_threads(null()), 0);
        pnj2k_image_free(null_mut());
        pnj2k_planes_free(null_mut());
        pnj2k_codestream_free(null_mut());
        pnj2k_cancel_free(null_mut());
        pnj2k_decoder_free(null_mut());
        pnj2k_buffer_free(null_mut());
        pnj2k_encoder_free(null_mut());
        pnj2k_pool_free(null_mut());
        pnj2k_cancel_raise(null());
        pnj2k_cancel_reset(null());
        assert!(!pnj2k_cancel_is_raised(null()));
        // NULL for an allocator is the system's.
        let d = pnj2k_decoder_new(null());
        assert!(!d.is_null());
        pnj2k_decoder_free(d);
        let e = pnj2k_encoder_new(null());
        assert!(!e.is_null());
        pnj2k_encoder_free(e);
    };
}

/// The functions `pnj2k.h` declares, each with whether it takes a pointer.
///
/// A declaration opens a line with its return type and names the function
/// just before its parameters' parenthesis, as cbindgen writes it.
fn header_functions() -> Vec<(&'static str, bool)> {
    let header = include_str!("../include/pnj2k.h");
    let mut functions = Vec::new();
    let mut start = 0;
    for line in header.split_inclusive('\n') {
        let at = start;
        start += line.len();
        if !line.starts_with(|c: char| c.is_ascii_alphabetic()) || line.starts_with("typedef") {
            continue;
        }
        let Some(open) = line.find('(') else {
            continue;
        };
        let name = line[..open]
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default();
        if name.starts_with("pnj2k_") {
            let params = &header[at + open + 1..];
            let params = &params[..params.find(')').expect("parameters end")];
            functions.push((name, params.contains('*')));
        }
    }
    functions
}

/// The identifiers in the code of this file's function `name`, its
/// comments left out.
fn called_in(name: &str) -> std::collections::BTreeSet<&'static str> {
    let source = include_str!("tests.rs");
    let body = source
        .split_once(&format!("\nfn {name}() {{\n"))
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .unwrap_or_else(|| panic!("tests.rs has fn {name}"))
        .0;
    body.lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .flat_map(|code| code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')))
        .collect()
}

/// Every function the header declares has a panic raised inside it, or is
/// shown to run no guard, by `panics_are_caught_at_the_boundary`,
/// `encoder_panics_are_caught_at_the_boundary` or
/// `transcoder_panics_are_caught_at_the_boundary`; and every one that takes
/// a pointer is given NULL by `null_pointers_are_refused` or
/// `transcoder_null_pointers_are_refused`. A function added to the header
/// fails this until those tests call it.
#[test]
fn every_function_the_header_declares_is_tested() {
    let declared = header_functions();
    assert!(
        declared.len() > 30,
        "{} functions in pnj2k.h",
        declared.len()
    );
    let mut panics = called_in("panics_are_caught_at_the_boundary");
    panics.extend(called_in("encoder_panics_are_caught_at_the_boundary"));
    panics.extend(called_in("transcoder_panics_are_caught_at_the_boundary"));
    let mut nulls = called_in("null_pointers_are_refused");
    nulls.extend(called_in("transcoder_null_pointers_are_refused"));
    let unpanicked: Vec<&str> = declared
        .iter()
        .filter(|&&(name, _)| !panics.contains(name))
        .map(|&(name, _)| name)
        .collect();
    assert!(unpanicked.is_empty(), "no panic raised in {unpanicked:?}");
    let never_null: Vec<&str> = declared
        .iter()
        .filter(|&&(name, pointer)| pointer && !nulls.contains(name))
        .map(|&(name, _)| name)
        .collect();
    assert!(never_null.is_empty(), "never given NULL: {never_null:?}");
}

/// A call that hands back an object sets `*out` to NULL on every failure,
/// a NULL decoder's included.
#[test]
fn out_is_null_after_every_failure() {
    let data = sample(1);
    let dangling = ptr::NonNull::<u8>::dangling().as_ptr();
    let mut cs: *mut pnj2k_codestream = dangling.cast();
    let mut planes: *mut pnj2k_planes = dangling.cast();
    let parsed = Dec::new();
    let parsed_cs = Cs::parse(&parsed, &data);
    // SAFETY: the decoders are NULL, which is checked; the out pointers
    // are valid.
    unsafe {
        let s = pnj2k_codestream_parse(null_mut(), data.as_ptr(), data.len(), null(), &raw mut cs);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(cs.is_null());
        let s = pnj2k_decode_planes(
            null_mut(),
            data.as_ptr(),
            data.len(),
            null(),
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(planes.is_null());
        planes = dangling.cast();
        let s = pnj2k_codestream_decode_planes(
            null_mut(),
            parsed_cs.0,
            data.as_ptr(),
            data.len(),
            null(),
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(planes.is_null());
    }
}

#[test]
fn owned_images_come_from_the_allocator_and_go_back() {
    let data = sample(3);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: valid allocator, data and image throughout.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert!(!img.pixels.is_null() && img.release.is_some());
        assert_eq!((img.size, img.stride), (8 * 8 * 3, 24));
        assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGB8 as u32);
        let pixels = std::slice::from_raw_parts(img.pixels, img.size);
        assert!(pixels.iter().all(|&v| v == 128));
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        drop(dec);
        // The image outlives its decoder.
        pnj2k_image_free(&raw mut img);
        assert!(img.pixels.is_null() && img.release.is_none());
        assert_eq!(c.frees.load(Ordering::Relaxed), 1);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        pnj2k_image_free(&raw mut img);
        assert_eq!(c.frees.load(Ordering::Relaxed), 1);
    };

    // The system allocator's images free the same way; the caller's own
    // buffer is left alone.
    let dec = Dec::new();
    let mut img = owned_image();
    let mut buf = [0u8; 64];
    let mut mine = image(&mut buf);
    // SAFETY: as above.
    unsafe {
        assert_eq!(
            pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        pnj2k_image_free(&raw mut img);
        assert!(img.pixels.is_null());
        let one = sample(1);
        assert_eq!(
            pnj2k_decode(dec.0, one.as_ptr(), one.len(), null(), &raw mut mine),
            PNJ2K_OK
        );
        pnj2k_image_free(&raw mut mine);
        assert_eq!(mine.pixels, buf.as_mut_ptr());
    }
}

/// An image info on an image whose pixels the decoder allocated rewrites
/// its size, but not the size its free gives back.
#[test]
fn image_info_on_an_allocated_image_keeps_what_its_free_needs() {
    let data = sample(1);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: valid allocator, decoder, codestream, params and image.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let cs = Cs::parse(&dec, &data);
        let mut img = owned_image();
        let s =
            pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let (pixels, release) = (img.pixels, img.release);
        let mut p = params();
        p.reduce = 1;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.width, img.height, img.size), (4, 4, 3 * 8 + 4));
        assert_eq!((img.pixels, img.release), (pixels, release));
        pnj2k_image_free(&raw mut img);
        assert!(img.pixels.is_null() && img.release.is_none());
    };
    assert_eq!(*c.mismatches.lock().unwrap(), []);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// A decode or a resize into an image whose pixels the decoder allocated
/// is refused until they are freed, rather than losing them.
#[test]
fn an_allocated_image_is_freed_before_it_is_filled_again() {
    let data = sample(1);
    let c = Counting::default();
    let a = allocator(&c);
    let enc = Enc::new();
    let px = [9u8; 64];
    // SAFETY: valid allocator, decoder, encoder, data and images.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let before = img;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(dec.error().contains("pnj2k_image_free"), "{}", dec.error());
        assert_eq!((img.pixels, img.release), (before.pixels, before.release));
        let s = pnj2k_resize(enc.0, &source(&px, 8, 8, 1), 4, 4, 0, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(enc.error().contains("pnj2k_image_free"), "{}", enc.error());
        pnj2k_image_free(&raw mut img);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        // Freed, it is filled again.
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        pnj2k_image_free(&raw mut img);
    };
    assert_eq!(*c.mismatches.lock().unwrap(), []);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// An image freed keeps nothing of the image it held: one with a longer
/// row decodes into the same struct.
#[test]
fn a_freed_image_takes_an_image_with_a_longer_row() {
    let (grey, rgb) = (sample(1), sample(3));
    let dec = Dec::new();
    let mut img = image(&mut []);
    img.pixels = null_mut();
    // SAFETY: a live decoder, readable data and an image for the decoder to
    // allocate, freed before it is filled again and once more at the end.
    unsafe {
        let s = pnj2k_decode(dec.0, grey.as_ptr(), grey.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(img.stride, 8);
        pnj2k_image_free(&raw mut img);
        assert_eq!((img.stride, img.size), (0, 0));
        let s = pnj2k_decode(dec.0, rgb.as_ptr(), rgb.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(img.stride, 24);
        pnj2k_image_free(&raw mut img);
    }
}

/// A caller's image handed to another call keeps the stride the last one
/// wrote, which the next takes for the stride asked for, as the header
/// says: a decode of a longer row into it is refused as too small until
/// the caller zeroes `stride`, and then fills the buffer, which is large
/// enough. Image info, which sizes a buffer, writes it alike.
#[test]
fn a_reused_image_takes_the_stride_it_holds() {
    let data = sample(1);
    let dec = Dec::new();
    let mut buf = vec![0u8; 64];
    let mut img = image(&mut buf);
    let cs = Cs::parse(&dec, &data);
    let at = |reduce: u32| {
        let mut p = params();
        p.reduce = reduce;
        p
    };
    let decode = |p: pnj2k_decode_params, img: &mut pnj2k_image| {
        // SAFETY: a live decoder, readable data, and an image over `buf`.
        unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, img) }
    };
    let describe = |p: pnj2k_decode_params, img: &mut pnj2k_image| {
        // SAFETY: a live decoder and codestream, and an image to describe.
        unsafe { pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, img) }
    };
    assert_eq!(decode(at(1), &mut img), PNJ2K_OK, "{}", dec.error());
    assert_eq!(img.stride, 4);
    assert_eq!(decode(at(0), &mut img), PNJ2K_BUFFER_TOO_SMALL);
    img.stride = 0;
    assert_eq!(decode(at(0), &mut img), PNJ2K_OK, "{}", dec.error());
    assert_eq!(img.stride, 8);
    let mut sized = image(&mut []);
    assert_eq!(describe(at(1), &mut sized), PNJ2K_OK, "{}", dec.error());
    assert_eq!((sized.stride, sized.size), (4, 16));
    assert_eq!(describe(at(0), &mut sized), PNJ2K_BUFFER_TOO_SMALL);
    sized.stride = 0;
    assert_eq!(describe(at(0), &mut sized), PNJ2K_OK, "{}", dec.error());
    assert_eq!((sized.stride, sized.size), (8, 64));
}

#[test]
fn an_allocator_that_refuses_is_out_of_memory() {
    let data = sample(1);
    let c = Counting {
        refuse: true,
        ..Counting::default()
    };
    let a = allocator(&c);
    // SAFETY: valid allocator, data and image.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
        assert!(img.pixels.is_null());
        let mut planes = null_mut();
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &raw mut planes);
        assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
        assert!(planes.is_null());
    }
}

#[test]
fn a_failed_owned_decode_gives_its_memory_back() {
    let data = sample(1);
    let c = Counting::default();
    let a = allocator(&c);
    let token = pnj2k_cancel_new();
    let mut p = params();
    p.cancel = token;
    // SAFETY: valid allocator, token, data and image.
    unsafe {
        pnj2k_cancel_raise(token);
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_CANCELLED);
        assert!(img.pixels.is_null());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        pnj2k_cancel_free(token);
    }
}

/// Gives `counting_alloc`'s memory a byte on, off `PNJ2K_ALIGNMENT`, as an
/// allocator that breaks its contract might.
unsafe extern "C" fn misaligned_alloc(user: *mut c_void, size: usize, align: usize) -> *mut c_void {
    // SAFETY: as `counting_alloc`'s contract; a byte more is asked for.
    let p = unsafe { counting_alloc(user, size + 1, align) };
    // SAFETY: inside the allocation, which holds a byte more.
    unsafe { p.cast::<u8>().add(1) }.cast()
}

/// Gives back what `misaligned_alloc` gave.
unsafe extern "C" fn misaligned_free(
    user: *mut c_void,
    ptr: *mut c_void,
    size: usize,
    align: usize,
) {
    // SAFETY: `misaligned_alloc` gave `ptr` a byte into its allocation.
    let p = unsafe { ptr.cast::<u8>().sub(1) };
    // SAFETY: as `counting_free`'s contract.
    unsafe { counting_free(user, p.cast(), size + 1, align) };
}

/// Memory a caller's allocator returns off `PNJ2K_ALIGNMENT` is given back
/// to it and the call refused, before the library forms a slice of
/// 16-bit samples there, or hands it out as aligned.
#[test]
fn memory_off_the_alignment_is_given_back_and_refused() {
    let data = sample(1);
    let c = Counting::default();
    let mut a = allocator(&c);
    a.allocate = Some(misaligned_alloc);
    a.deallocate = Some(misaligned_free);
    // SAFETY: valid allocator, data, image, planes, source, params and
    // buffer.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", dec.error());
        assert!(dec.error().contains("aligned"), "{}", dec.error());
        assert!(img.pixels.is_null());
        // 16-bit pixels, which the decode writes as `u16`s.
        let mut p = params();
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY16 as u32;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", dec.error());
        assert!(img.pixels.is_null());
        let mut planes = null_mut();
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &raw mut planes);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", dec.error());
        assert!(planes.is_null());
        let enc = Enc(pnj2k_encoder_new(&raw const a));
        let px = gradient(8, 8, false);
        let mut buf = buffer();
        let s = pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), &raw mut buf);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", enc.error());
        assert!(buf.data.is_null());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 4);
        assert_eq!(c.frees.load(Ordering::Relaxed), 4);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn cancellation_tokens_cancel_until_reset() {
    let data = sample(1);
    let dec = Dec::new();
    let token = pnj2k_cancel_new();
    let mut p = params();
    p.cancel = token;
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, token, data and image.
    unsafe {
        assert!(!pnj2k_cancel_is_raised(token));
        pnj2k_cancel_raise(token);
        assert!(pnj2k_cancel_is_raised(token));
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_CANCELLED);
        assert_eq!(dec.error(), "cancelled");
        pnj2k_cancel_reset(token);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        pnj2k_cancel_free(token);
    }
}

#[test]
fn codestreams_describe_their_headers() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let mut i = info();
    let mut comp = pnj2k_component {
        is_signed: true,
        ..component()
    };
    let mut com = pnj2k_comment {
        registration: 9,
        ..comment()
    };
    // SAFETY: valid codestream and structs.
    unsafe {
        assert_eq!(pnj2k_codestream_info(cs.0, &raw mut i), PNJ2K_OK);
        assert_eq!((i.width, i.components, i.max_reduce), (8, 3, 1));
        assert_eq!(pnj2k_codestream_component(cs.0, 2, &raw mut comp), PNJ2K_OK);
        assert_eq!(
            (comp.precision, comp.dx, comp.dy, comp.is_signed),
            (8, 1, 1, false)
        );
        assert_eq!(
            pnj2k_codestream_component(cs.0, 3, &raw mut comp),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_codestream_comment_count(cs.0), 1);
        assert_eq!(pnj2k_codestream_comment(cs.0, 0, &raw mut com), PNJ2K_OK);
        assert_eq!(std::slice::from_raw_parts(com.data, com.len), b"pnj2k");
        assert_eq!(com.registration, 1);
        assert_eq!(
            pnj2k_codestream_comment(cs.0, 1, &raw mut com),
            PNJ2K_INVALID_ARGUMENT
        );
    }
}

#[test]
fn parse_params_set_the_mode_and_limits() {
    let data = sample(1);
    let cut = &data[..data.len() - 2];
    let dec = Dec::new();
    let mut cs = null_mut();
    let mut pp = parse_params();
    // SAFETY: valid decoder, data, params and out pointer.
    unsafe {
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        let s = pnj2k_codestream_parse(dec.0, cut.as_ptr(), cut.len(), &raw const pp, &raw mut cs);
        assert_eq!(s, PNJ2K_STRICT, "{}", dec.error());
        assert!(cs.is_null());
        pp.mode = 7;
        let s =
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &raw const pp, &raw mut cs);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        pp = parse_params();
        pp.max_width = 4;
        let s =
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &raw const pp, &raw mut cs);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        pp = parse_params();
        pp.max_decoded_bytes = 1;
        let mut p = params();
        p.parse = &raw const pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        // The layout limit holds a codestream's reach and decodes.
        pp = parse_params();
        pp.max_layout_bytes = 1;
        let s =
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &raw const pp, &raw mut cs);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let mut r = reach();
        let s = pnj2k_codestream_reach(dec.0, cs, data.as_ptr(), data.len(), &raw mut r);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        let s = pnj2k_codestream_decode(dec.0, cs, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        pnj2k_codestream_free(cs);
        // The volume limit holds a tile's walk, and a decode warns past it:
        // here a POC of two volumes, each of every packet.
        let mut poc = data.clone();
        let at = poc.windows(2).position(|w| w == [0xFF, 0x64]).unwrap();
        let volume = [0, 0, 0, 1, 33, 1, 0];
        let segment = [0xFF, 0x5F, 0, 16].into_iter().chain(volume).chain(volume);
        poc.splice(at..at, segment);
        pp = parse_params();
        pp.max_progression_volumes = 1;
        p.parse = &raw const pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        let mut w = warning();
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_TOO_MANY_VOLUMES;
        assert_eq!((w.kind, w.tile), (kind as u32, 0));
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        p.parse = &raw const pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_STRICT);
        pp.max_progression_volumes = 0;
        p.parse = &raw const pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
    }
}

#[test]
fn warnings_describe_what_was_worked_around() {
    let data = sample(1);
    let cut = &data[..data.len() - 2];
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut w = warning();
    // SAFETY: valid decoder, data, image and warning.
    unsafe {
        let s = pnj2k_decode(dec.0, cut.as_ptr(), cut.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(w.kind, pnj2k_warning_kind::PNJ2K_WARNING_TRUNCATED as u32);
        let message = CStr::from_ptr(w.message).to_str().unwrap();
        assert!(message.contains("ends"), "{message}");
        assert_eq!(
            pnj2k_decoder_warning(dec.0, 1, &raw mut w),
            PNJ2K_INVALID_ARGUMENT
        );
        // Bytes after EOC, at the offset where EOC ends.
        let mut longer = data.clone();
        longer.push(0);
        let s = pnj2k_decode(dec.0, longer.as_ptr(), longer.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(
            w.kind,
            pnj2k_warning_kind::PNJ2K_WARNING_TRAILING_DATA as u32
        );
        assert_eq!(w.offset, data.len() as u64);
        // A clean decode clears them.
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
    }
}

/// A codestream that declares Profile 0 but breaks one of its restrictions
/// decodes with a warning of that kind, and fails in strict mode: here
/// code-blocks coded with selective arithmetic coding bypass.
#[test]
fn a_broken_profile_restriction_warns() {
    let mut data = sample(1);
    data[6..8].copy_from_slice(&[0, 1]);
    let cod = data.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    data[cod + 12] = 1;
    let dec = Dec::new();
    let mut w = warning();
    let mut pp = parse_params();
    // SAFETY: valid decoder, data, params, image and warning.
    unsafe {
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_PROFILE_RESTRICTION;
        assert_eq!(w.kind, kind as u32);
        let message = CStr::from_ptr(w.message).to_str().unwrap();
        assert!(message.contains("code-block style"), "{message}");
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        let mut p = params();
        p.parse = &raw const pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_STRICT);
    }
}

/// `codestream` in a JP2 file of `boxes` before its codestream box.
fn jp2_file(boxes: &[(&[u8; 4], &[u8])], codestream: &[u8]) -> Vec<u8> {
    let mut f = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    for (kind, contents) in boxes.iter().copied().chain([(b"jp2c", codestream)]) {
        f.extend_from_slice(&((contents.len() + 8) as u32).to_be_bytes());
        f.extend_from_slice(kind);
        f.extend_from_slice(contents);
    }
    f
}

#[test]
fn jp2_box_warnings_name_the_box() {
    let ihdr = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0];
    let mut jp2h = vec![0, 0, 0, 22];
    jp2h.extend_from_slice(b"ihdr");
    jp2h.extend_from_slice(&ihdr);
    jp2h.extend_from_slice(&[0, 0, 0, 15]);
    jp2h.extend_from_slice(b"colr\x01\x00\x00\x00\x00\x00\x11");
    let data = jp2_file(&[(b"jp2h", &jp2h)], &sample(1));
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut w = warning();
    // SAFETY: valid decoder, data, image and warning.
    unsafe {
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(w.kind, pnj2k_warning_kind::PNJ2K_WARNING_MISSING_BOX as u32);
        assert_eq!(w.code, u32::from_be_bytes(*b"ftyp"));
        // A second header box, ignored where it lies.
        let ftyp = b"jp2 \0\0\0\0jp2 ";
        let data = jp2_file(
            &[(b"ftyp", ftyp), (b"jp2h", &jp2h), (b"jp2h", &jp2h)],
            &sample(1),
        );
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(
            w.kind,
            pnj2k_warning_kind::PNJ2K_WARNING_MISPLACED_BOX as u32
        );
        assert_eq!(w.code, u32::from_be_bytes(*b"jp2h"));
        assert_eq!(w.offset, (12 + 20 + 8 + jp2h.len()) as u64);
    }
}

/// `PNJ2K_SRGB` takes a JP2 file's grey through its monochrome profile,
/// and is refused with components named and by `pnj2k_decode_planes`.
#[test]
fn srgb_converts_a_jp2_files_grey() {
    let ihdr = [0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0];
    // A monochrome input profile whose grey curve is a gamma of 1.8.
    let mut profile = vec![0u8; 128];
    profile[12..16].copy_from_slice(b"scnr");
    profile[16..20].copy_from_slice(b"GRAY");
    profile[20..24].copy_from_slice(b"XYZ ");
    profile.extend_from_slice(&1u32.to_be_bytes());
    profile.extend_from_slice(b"kTRC");
    profile.extend_from_slice(&144u32.to_be_bytes());
    profile.extend_from_slice(&14u32.to_be_bytes());
    profile.extend_from_slice(b"curv\0\0\0\0\0\0\0\x01\x01\xCD");
    let size = profile.len() as u32;
    profile[..4].copy_from_slice(&size.to_be_bytes());
    let mut jp2h = vec![0, 0, 0, 22];
    jp2h.extend_from_slice(b"ihdr");
    jp2h.extend_from_slice(&ihdr);
    jp2h.extend_from_slice(&(profile.len() as u32 + 11).to_be_bytes());
    jp2h.extend_from_slice(b"colr\x02\x00\x00");
    jp2h.extend_from_slice(&profile);
    let ftyp = b"jp2 \0\0\0\0jp2 ";
    let data = jp2_file(&[(b"ftyp", ftyp), (b"jp2h", &jp2h)], &sample(1));
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut p = params();
    p.flags = PNJ2K_SRGB;
    // SAFETY: valid decoder, data, params, images and planes.
    unsafe {
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        // Mid-grey through the curve: (128 / 255)^1.8, sRGB-encoded.
        assert!(buf.iter().all(|&v| v == 146), "{buf:?}");
        let mut img = image(&mut buf);
        let plain = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(plain, PNJ2K_OK);
        assert!(buf.iter().all(|&v| v == 128));
        p.component_count = 1;
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_REQUEST);
        p.component_count = 0;
        let mut planes = null_mut();
        let s = pnj2k_decode_planes(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_INVALID_REQUEST);
        assert!(planes.is_null());
    }
}

#[test]
fn invalid_box_warnings_have_a_kind() {
    // An image header box a column wider than SIZ's image.
    let mut jp2h = vec![0, 0, 0, 22];
    jp2h.extend_from_slice(b"ihdr");
    jp2h.extend_from_slice(&[0, 0, 0, 8, 0, 0, 0, 9, 0, 1, 7, 7, 0, 0]);
    jp2h.extend_from_slice(&[0, 0, 0, 15]);
    jp2h.extend_from_slice(b"colr\x01\x00\x00\x00\x00\x00\x11");
    let ftyp = b"jp2 \0\0\0\0jp2 ";
    let data = jp2_file(&[(b"ftyp", ftyp), (b"jp2h", &jp2h)], &sample(1));
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut w = warning();
    // SAFETY: valid decoder, data, image and warning.
    unsafe {
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_INVALID_BOX;
        assert_eq!(w.kind, kind as u32);
        assert_eq!(w.code, u32::from_be_bytes(*b"ihdr"));
        assert_eq!(w.offset, 12 + 20 + 8);
    }
}

/// A second COD marker segment and a tile-part whose TPsot is 1 where 0
/// is due reach C with their kinds, the marker code and the offsets.
#[test]
fn segment_and_tile_part_warnings_keep_their_fields() {
    let mut data = sample(1);
    let cod = data.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    let segment = data[cod..cod + 14].to_vec();
    data.splice(cod + 14..cod + 14, segment);
    let sot = data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
    data[sot + 10] = 1;
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut w = warning();
    // SAFETY: valid decoder, data, image and warning.
    unsafe {
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 2);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_DUPLICATE_SEGMENT;
        assert_eq!(w.kind, kind as u32);
        assert_eq!((w.code, w.offset), (0xFF52, cod as u64 + 14));
        assert_eq!(pnj2k_decoder_warning(dec.0, 1, &raw mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_TILE_PART_ORDER;
        assert_eq!(w.kind, kind as u32);
        assert_eq!((w.code, w.offset), (0, sot as u64));
    }
}

/// The variants of `pnj2k::Warning`, by name, as `error.rs` declares them.
fn warning_variants() -> Vec<String> {
    variants("Warning")
}

/// The variants of the enum `name` of `error.rs`, `Warning` or `Error`, by
/// name: the lines between `pub enum <name> {` and its closing brace that
/// a variant's name begins, four spaces in.
fn variants(name: &str) -> Vec<String> {
    let source = include_str!("../../pnj2k/src/error.rs");
    let body = source
        .split_once(&format!("pub enum {name} {{"))
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .unwrap_or_else(|| panic!("error.rs declares pub enum {name}"))
        .0;
    body.lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()))
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect()
        })
        .collect()
}

/// Every warning the library has reaches C with a kind of its own, and
/// with the marker code or box type, offset and tile it carries, never as
/// `PNJ2K_WARNING_OTHER`. A variant added to `pnj2k::Warning` fails this
/// until it is given a kind here and in `warning_fields`.
#[test]
fn every_warning_has_a_kind_of_its_own() {
    use pnj2k::Warning as W;
    use pnj2k_warning_kind::{
        PNJ2K_WARNING_BAD_HT_CODE_BLOCK, PNJ2K_WARNING_BAD_PACKET_HEADER,
        PNJ2K_WARNING_BAD_SEGMENT_LENGTH, PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL,
        PNJ2K_WARNING_BAD_TERMINATION, PNJ2K_WARNING_BAD_TILE_INDEX,
        PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH, PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED,
        PNJ2K_WARNING_DUPLICATE_SEGMENT, PNJ2K_WARNING_HT_NOT_DECLARED,
        PNJ2K_WARNING_HT_RESTRICTION, PNJ2K_WARNING_INVALID_BOX, PNJ2K_WARNING_INVALID_SEGMENT,
        PNJ2K_WARNING_LENGTH_MISMATCH, PNJ2K_WARNING_LENGTH_PAST_END,
        PNJ2K_WARNING_MARKER_IN_CODE_BLOCK, PNJ2K_WARNING_MISPLACED_BOX,
        PNJ2K_WARNING_MISPLACED_MARKER, PNJ2K_WARNING_MISSING_BOX, PNJ2K_WARNING_MISSING_EPH,
        PNJ2K_WARNING_MISSING_TILE, PNJ2K_WARNING_NO_TILE_PARTS, PNJ2K_WARNING_OTHER,
        PNJ2K_WARNING_PACKED_HEADER_SPLIT, PNJ2K_WARNING_PROFILE_RESTRICTION,
        PNJ2K_WARNING_PROGRESSION_SAMPLING, PNJ2K_WARNING_SEGMENT_OVERRUN,
        PNJ2K_WARNING_TILE_PART_ORDER, PNJ2K_WARNING_TOO_MANY_PASSES,
        PNJ2K_WARNING_TOO_MANY_VOLUMES, PNJ2K_WARNING_TRAILING_DATA,
        PNJ2K_WARNING_TRAILING_PACKET_DATA, PNJ2K_WARNING_TRUNCATED, PNJ2K_WARNING_UNKNOWN_MARKER,
    };
    let all = [
        (W::Truncated, PNJ2K_WARNING_TRUNCATED, 0, 0, 0),
        (
            W::TrailingData { offset: 1 },
            PNJ2K_WARNING_TRAILING_DATA,
            0,
            1,
            0,
        ),
        (
            W::LengthPastEnd { offset: 2 },
            PNJ2K_WARNING_LENGTH_PAST_END,
            0,
            2,
            0,
        ),
        (
            W::LengthMismatch { offset: 3 },
            PNJ2K_WARNING_LENGTH_MISMATCH,
            0,
            3,
            0,
        ),
        (
            W::UnknownMarker {
                code: 0xFF30,
                offset: 4,
                defined_by: None,
            },
            PNJ2K_WARNING_UNKNOWN_MARKER,
            0xFF30,
            4,
            0,
        ),
        (
            W::SegmentOverrun {
                code: 0xFF55,
                offset: 5,
            },
            PNJ2K_WARNING_SEGMENT_OVERRUN,
            0xFF55,
            5,
            0,
        ),
        (
            W::BadSegmentLength {
                code: 0xFF5C,
                offset: 6,
            },
            PNJ2K_WARNING_BAD_SEGMENT_LENGTH,
            0xFF5C,
            6,
            0,
        ),
        (
            W::InvalidSegment {
                code: 0xFF5F,
                offset: 7,
            },
            PNJ2K_WARNING_INVALID_SEGMENT,
            0xFF5F,
            7,
            0,
        ),
        (
            W::PackedHeaderSplit {
                code: 0xFF60,
                offset: 8,
            },
            PNJ2K_WARNING_PACKED_HEADER_SPLIT,
            0xFF60,
            8,
            0,
        ),
        (
            W::MisplacedMarker {
                code: 0xFF51,
                offset: 9,
            },
            PNJ2K_WARNING_MISPLACED_MARKER,
            0xFF51,
            9,
            0,
        ),
        (
            W::DuplicateSegment {
                code: 0xFF52,
                offset: 10,
            },
            PNJ2K_WARNING_DUPLICATE_SEGMENT,
            0xFF52,
            10,
            0,
        ),
        (W::NoTileParts, PNJ2K_WARNING_NO_TILE_PARTS, 0, 0, 0),
        (
            W::MissingTile { tile: 25 },
            PNJ2K_WARNING_MISSING_TILE,
            0,
            0,
            25,
        ),
        (
            W::TilePartOrder { offset: 11 },
            PNJ2K_WARNING_TILE_PART_ORDER,
            0,
            11,
            0,
        ),
        (
            W::BadTileIndex { offset: 12 },
            PNJ2K_WARNING_BAD_TILE_INDEX,
            0,
            12,
            0,
        ),
        (
            W::BadPacketHeader { tile: 13 },
            PNJ2K_WARNING_BAD_PACKET_HEADER,
            0,
            0,
            13,
        ),
        (
            W::MissingEph { tile: 14 },
            PNJ2K_WARNING_MISSING_EPH,
            0,
            0,
            14,
        ),
        (
            W::MarkerInCodeBlock { tile: 15 },
            PNJ2K_WARNING_MARKER_IN_CODE_BLOCK,
            0,
            0,
            15,
        ),
        (
            W::TooManyPasses { tile: 16 },
            PNJ2K_WARNING_TOO_MANY_PASSES,
            0,
            0,
            16,
        ),
        (
            W::BackgroundPastMb { tile: 37 },
            pnj2k_warning_kind::PNJ2K_WARNING_BACKGROUND_PAST_MB,
            0,
            0,
            37,
        ),
        (
            W::BadSegmentationSymbol { tile: 17 },
            PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL,
            0,
            0,
            17,
        ),
        (
            W::BadHtCodeBlock { tile: 18 },
            PNJ2K_WARNING_BAD_HT_CODE_BLOCK,
            0,
            0,
            18,
        ),
        (
            W::ColourTransformSkipped { tile: 19 },
            PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED,
            0,
            0,
            19,
        ),
        (
            W::ColourTransformDepth { tile: 20 },
            PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH,
            0,
            0,
            20,
        ),
        (
            W::TooManyVolumes { tile: 21 },
            PNJ2K_WARNING_TOO_MANY_VOLUMES,
            0,
            0,
            21,
        ),
        (
            W::ProgressionSampling { tile: 22 },
            PNJ2K_WARNING_PROGRESSION_SAMPLING,
            0,
            0,
            22,
        ),
        (
            W::BadTermination { tile: 23 },
            PNJ2K_WARNING_BAD_TERMINATION,
            0,
            0,
            23,
        ),
        (
            W::TrailingPacketData { offset: 24 },
            PNJ2K_WARNING_TRAILING_PACKET_DATA,
            0,
            24,
            0,
        ),
        (W::HtNotDeclared, PNJ2K_WARNING_HT_NOT_DECLARED, 0, 0, 0),
        (
            W::ProfileRestriction {
                profile: 1,
                restriction: "tiles",
            },
            PNJ2K_WARNING_PROFILE_RESTRICTION,
            0,
            0,
            0,
        ),
        (
            W::HtRestriction {
                restriction: "RGN marker segment",
            },
            PNJ2K_WARNING_HT_RESTRICTION,
            0,
            0,
            0,
        ),
        (
            W::MissingBox { kind: *b"ftyp" },
            PNJ2K_WARNING_MISSING_BOX,
            u32::from_be_bytes(*b"ftyp"),
            0,
            0,
        ),
        (
            W::MisplacedBox {
                kind: *b"jp2h",
                offset: 23,
            },
            PNJ2K_WARNING_MISPLACED_BOX,
            u32::from_be_bytes(*b"jp2h"),
            23,
            0,
        ),
        (
            W::InvalidBox {
                kind: *b"ihdr",
                offset: 24,
            },
            PNJ2K_WARNING_INVALID_BOX,
            u32::from_be_bytes(*b"ihdr"),
            24,
            0,
        ),
    ];
    let mut named: Vec<String> = all
        .iter()
        .map(|(w, ..)| {
            format!("{w:?}")
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect()
        })
        .collect();
    named.sort();
    let mut declared = warning_variants();
    declared.sort();
    assert_eq!(named, declared, "a Warning variant without a C kind here");
    let mut kinds = std::collections::HashSet::new();
    for (w, kind, code, offset, tile) in &all {
        let fields = crate::decoder::warning_fields(w);
        assert_eq!(fields, (*kind, *code, *offset, *tile), "{w:?}");
        assert_ne!(*kind, PNJ2K_WARNING_OTHER, "{w:?}");
        assert!(kinds.insert(*kind), "{w:?} shares {kind:?}");
    }
}

/// Every error the library has reaches C as a status that names its kind,
/// and only a bug of the library's as `PNJ2K_INTERNAL`, which the header
/// keeps for one: a panic caught at the boundary, a check that failed, or
/// one of its own executors, the only ones C has, that left a job unrun. `pnj2k::Error` is non-exhaustive, so `Fail::status`
/// compiles with a variant it does not name: a variant added to it fails
/// this until it is given a status there and here.
#[test]
fn every_error_has_a_status_of_its_own() {
    use pnj2k::Error as E;
    let all = [
        (E::NotJpeg2000, PNJ2K_NOT_JPEG2000),
        (E::Truncated, PNJ2K_TRUNCATED),
        (
            E::Invalid {
                what: "a field",
                offset: 1,
            },
            PNJ2K_INVALID_DATA,
        ),
        (E::Unsupported("a capability"), PNJ2K_UNSUPPORTED),
        (
            E::LimitExceeded {
                what: "a size",
                value: 2,
                limit: 1,
            },
            PNJ2K_LIMIT_EXCEEDED,
        ),
        (E::InvalidRequest("a request"), PNJ2K_INVALID_REQUEST),
        (E::InvalidImage("an image".to_owned()), PNJ2K_INVALID_IMAGE),
        // The header gives both as an invalid request (c-api.md, Statuses).
        (
            E::InvalidParameter("a parameter".to_owned()),
            PNJ2K_INVALID_REQUEST,
        ),
        (E::OutOfMemory, PNJ2K_OUT_OF_MEMORY),
        (E::DataMismatch, PNJ2K_DATA_MISMATCH),
        (E::Strict(pnj2k::Warning::Truncated), PNJ2K_STRICT),
        (E::Cancelled, PNJ2K_CANCELLED),
        (E::ExecutorStopped, PNJ2K_INTERNAL),
        (E::Internal("a check"), PNJ2K_INTERNAL),
    ];
    let mut named: Vec<String> = all
        .iter()
        .map(|(e, _)| {
            format!("{e:?}")
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect()
        })
        .collect();
    named.sort();
    let mut declared = variants("Error");
    declared.sort();
    assert_eq!(named, declared, "an Error variant without a C status here");
    for (e, status) in all {
        let bug = matches!(e, E::ExecutorStopped | E::Internal(_));
        let got = crate::ffi::Fail::Codec(e).status();
        assert_eq!(got, status, "{status}");
        assert_eq!(got == PNJ2K_INTERNAL, bug, "{status}");
    }
}

#[test]
fn reach_without_and_after_a_decode() {
    let data = sample(1);
    let cut = &data[..data.len() - 3];
    let dec = Dec::new();
    let mut r = reach();
    // SAFETY: valid decoder, codestream, data and structs.
    unsafe {
        assert_eq!(
            pnj2k_decoder_reach(dec.0, &raw mut r),
            PNJ2K_INVALID_ARGUMENT
        );
        let cs = Cs::parse(&dec, cut);
        let s = pnj2k_codestream_reach(dec.0, cs.0, cut.as_ptr(), cut.len(), &raw mut r);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(
            (r.levels, r.complete, r.layers[0], r.layers[1]),
            (2, false, 0, 1)
        );
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s =
            pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), null(), &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        let mut after = reach();
        assert_eq!(pnj2k_decoder_reach(dec.0, &raw mut after), PNJ2K_OK);
        assert_eq!(
            (after.levels, after.complete, after.layers[0]),
            (2, true, 1)
        );
        // A decode discarding a level reads no further than the lowest
        // resolution's packet, and counts from the one discard.
        let mut p = params();
        p.reduce = 1;
        let mut small = [0u8; 16];
        let mut half = image(&mut small);
        let s = pnj2k_codestream_decode(
            dec.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut half,
        );
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let mut reduced = reach();
        assert_eq!(pnj2k_decoder_reach(dec.0, &raw mut reduced), PNJ2K_OK);
        assert_eq!(
            (reduced.first, reduced.levels, reduced.complete),
            (1, 2, false)
        );
        assert_eq!((reduced.layers[0], reduced.layers[1]), (0, 1));
        // A failure forgets it.
        let s = pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), 4, null(), &raw mut img);
        assert_eq!(s, PNJ2K_DATA_MISMATCH);
        assert_eq!(
            pnj2k_decoder_reach(dec.0, &raw mut after),
            PNJ2K_INVALID_ARGUMENT
        );
    }
}

#[test]
fn codestreams_extend_over_appended_bytes() {
    let data = sample(1);
    let short = &data[..data.len() - 6];
    let dec = Dec::new();
    let cs = Cs::parse(&dec, short);
    let mut r = reach();
    // SAFETY: valid decoder, codestream, data and reach.
    unsafe {
        assert_eq!(
            pnj2k_codestream_extend(dec.0, cs.0, data.as_ptr(), data.len()),
            PNJ2K_OK
        );
        let s = pnj2k_codestream_reach(dec.0, cs.0, data.as_ptr(), data.len(), &raw mut r);
        assert_eq!(s, PNJ2K_OK);
        assert!(r.complete);
        let s = pnj2k_codestream_extend(dec.0, cs.0, short.as_ptr(), short.len());
        assert_eq!(s, PNJ2K_DATA_MISMATCH);
        // Still the codestream it was.
        let s = pnj2k_codestream_reach(dec.0, cs.0, data.as_ptr(), data.len(), &raw mut r);
        assert_eq!(s, PNJ2K_OK);
        assert!(r.complete);
    }
}

/// A stream given a file a byte more at a time waits, holds the main header
/// alone, then parses the rest, and at each length gives the codestream,
/// the warnings and the decode that the calls it makes give on their own;
/// then, reset, the next file.
#[test]
fn a_stream_gives_what_the_calls_it_makes_give() {
    let by_hand = |dec: &Dec, data: &[u8]| {
        let (p, n) = (data.as_ptr(), data.len());
        let mut cs = null_mut();
        // SAFETY: valid decoder, data and out pointer.
        let mut s = unsafe { pnj2k_codestream_parse(dec.0, p, n, null(), &raw mut cs) };
        if s == PNJ2K_TRUNCATED {
            // SAFETY: as above.
            s = unsafe { pnj2k_codestream_parse_main_header(dec.0, p, n, null(), &raw mut cs) };
        }
        (s == PNJ2K_OK).then_some(Cs(cs))
    };
    let kinds = |dec: &Dec| -> Vec<u32> {
        // SAFETY: a valid decoder and warning.
        unsafe {
            (0..pnj2k_decoder_warning_count(dec.0))
                .map(|i| {
                    let mut w = warning();
                    assert_eq!(pnj2k_decoder_warning(dec.0, i, &raw mut w), PNJ2K_OK);
                    w.kind
                })
                .collect()
        }
    };
    let decoded = |dec: &Dec, cs: *const pnj2k_codestream, data: &[u8]| {
        let mut buf = [0u8; 192];
        let mut img = image(&mut buf);
        let (p, n) = (data.as_ptr(), data.len());
        // SAFETY: valid decoder, codestream, data and image.
        let s = unsafe { pnj2k_codestream_decode(dec.0, cs, p, n, null(), &raw mut img) };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        buf
    };
    let (dec, other) = (Dec::new(), Dec::new());
    let stream = Streamed::new(null());
    for file in [sample(1), sample(3)] {
        assert_eq!(stream.at(), (0, 0, false));
        let mut states = Vec::new();
        for n in 0..=file.len() {
            let data = &file[..n];
            assert_eq!(stream.update(&dec, data), PNJ2K_OK, "{}", dec.error());
            let warned = kinds(&dec);
            let (state, parsed, has) = stream.at();
            if states.last() != Some(&state) {
                states.push(state);
            }
            let want = by_hand(&other, data);
            assert_eq!((parsed, has), (if has { n } else { 0 }, want.is_some()));
            let Some(want) = want else {
                assert_eq!(warned, [0u32; 0]);
                continue;
            };
            assert_eq!(warned, kinds(&other), "{n} bytes");
            // SAFETY: a live stream, not updated until its codestream was
            // last used.
            let cs = unsafe { pnj2k_stream_codestream(stream.0) };
            assert_eq!(decoded(&dec, cs, data), decoded(&other, want.0, data));
        }
        assert_eq!(states, [0, 1, 2]);
        // SAFETY: a live stream, its codestream not used again.
        unsafe { pnj2k_stream_reset(stream.0) };
    }
}

/// A stream's update that fails keeps its state, its codestream and the
/// length it was parsed from, with the message on the decoder; the stream's
/// parameters hold for every file, and malformed ones make no stream.
#[test]
fn a_stream_that_fails_stays_as_it_was() {
    let (file, other) = (sample(1), sample(3));
    let dec = Dec::new();
    let stream = Streamed::new(null());
    assert_eq!(stream.update(&dec, b"not a file"), PNJ2K_NOT_JPEG2000);
    assert_ne!(dec.error(), "");
    assert_eq!(stream.at(), (0, 0, false));
    let half = file.len() - 6;
    assert_eq!(stream.update(&dec, &file[..half]), PNJ2K_OK);
    for data in [&file[..half - 1], &other] {
        assert_eq!(stream.update(&dec, data), PNJ2K_DATA_MISMATCH);
        assert_eq!(stream.at(), (2, half, true));
    }
    assert_eq!(stream.update(&dec, &file), PNJ2K_OK);
    assert_eq!(stream.at(), (2, file.len(), true));

    let mut p = parse_params();
    p.max_components = 1;
    p.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
    let strict = Streamed::new(&raw const p);
    for _ in 0..2 {
        // Cut in the tile-part's header it waits, and in its packet data
        // it is refused, as a whole file cut there is.
        assert_eq!(strict.update(&dec, &file[..half]), PNJ2K_OK);
        assert_eq!(strict.update(&dec, &file[..half + 3]), PNJ2K_STRICT);
        assert_eq!(strict.update(&dec, &other), PNJ2K_LIMIT_EXCEEDED);
        assert_eq!(strict.at(), (0, 0, false));
        assert_eq!(strict.update(&dec, &file), PNJ2K_OK);
        // SAFETY: a live stream.
        unsafe { pnj2k_stream_reset(strict.0) };
    }
    // A tile-part of length 0 runs to the end of the codestream, so cut in
    // its packet data it waits.
    let mut open = file.clone();
    let sot = open.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
    open[sot + 6..sot + 10].fill(0);
    assert_eq!(strict.update(&dec, &open[..half + 3]), PNJ2K_OK);
    assert_eq!(strict.at(), (0, 0, false));
    assert_eq!(strict.update(&dec, &open), PNJ2K_OK);
    assert_eq!(strict.at(), (2, open.len(), true));

    // SAFETY: malformed parameters, which are checked.
    unsafe {
        p.mode = 2;
        assert!(pnj2k_stream_new(&raw const p).is_null());
        p.mode = 0;
        p.struct_size = 4;
        assert!(pnj2k_stream_new(&raw const p).is_null());
    }
}

/// Each stream state is a value of its own, in the order they come.
#[test]
fn every_stream_state_has_a_value_of_its_own() {
    use pnj2k::StreamState as S;
    let states = [S::Waiting, S::HeaderOnly, S::Parsed];
    let values = states.map(|s| crate::stream::state_value(s) as u32);
    assert_eq!(values, [0, 1, 2]);
}

/// The levels to discard for a size are the library's, and an info says
/// whether the codestream is an HTJ2K one.
#[test]
fn a_codestream_gives_the_reduce_for_a_size_and_whether_it_is_ht() {
    let px = gradient(64, 48, false);
    let src = source(&px, 64, 48, 3);
    let dec = Dec::new();
    for ht in [false, true] {
        let mut c = codestream_params();
        c.fields = PNJ2K_CS_BLOCK_STYLE | PNJ2K_CS_LEVELS;
        c.block_style = if ht { PNJ2K_BLOCK_HT } else { 0 };
        c.levels = 3;
        let mut p = encode_params();
        p.codestream = &raw const c;
        let bytes = encoded(&src, &p).unwrap();
        let cs = Cs::parse(&dec, &bytes);
        let (mut parsed, mut probed) = (info(), info());
        // SAFETY: valid codestream, data and infos.
        unsafe {
            assert_eq!(pnj2k_codestream_info(cs.0, &raw mut parsed), PNJ2K_OK);
            let s = pnj2k_probe(bytes.as_ptr(), bytes.len(), &raw mut probed);
            assert_eq!(s, PNJ2K_OK);
            assert_eq!((parsed.ht, probed.ht), (ht, ht));
            for (width, height, reduce) in [(16, 12, 2), (17, 12, 1), (1, 1, 3), (65, 1, 0)] {
                let got = pnj2k_codestream_reduce_for(cs.0, width, height);
                assert_eq!(got, reduce, "{width}x{height}");
            }
        }
    }
}

#[test]
fn codestreams_parse_again_reuses_and_keeps_options() {
    let encode_rgb = |val: u8| {
        let px = vec![val; 16 * 16 * 3];
        let enc = Enc::new();
        let mut buf = buffer();
        // SAFETY: valid encoder, source and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &raw mut buf) };
        assert_eq!(s, PNJ2K_OK, "{}", enc.error());
        let out = contents(&buf);
        // SAFETY: the buffer an encode filled, freed once.
        unsafe { pnj2k_buffer_free(&raw mut buf) };
        out
    };
    let a = encode_rgb(40);
    let b = encode_rgb(200);
    let grey = sample(1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &a);
    let mut out = [0u8; 16 * 16 * 3];
    let mut inf = info();
    // SAFETY: valid decoder, codestream, data, info and image buffers.
    unsafe {
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_codestream_decode(dec.0, cs.0, a.as_ptr(), a.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(out.iter().all(|&v| v.abs_diff(40) <= 2));

        // Same main header, different pixels.
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, cs.0, b.as_ptr(), b.len()),
            PNJ2K_OK,
            "{}",
            dec.error()
        );
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_codestream_decode(dec.0, cs.0, b.as_ptr(), b.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(out.iter().all(|&v| v.abs_diff(200) <= 2));

        // Prefix records truncation warning on the decoder.
        let cut = &b[..b.len() - 4];
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, cs.0, cut.as_ptr(), cut.len()),
            PNJ2K_OK
        );
        let n_warn = pnj2k_decoder_warning_count(dec.0);
        assert!(n_warn >= 1);
        let mut saw_truncated = false;
        for i in 0..n_warn {
            let mut w = warning();
            assert_eq!(pnj2k_decoder_warning(dec.0, i, &raw mut w), PNJ2K_OK);
            if w.kind == pnj2k_warning_kind::PNJ2K_WARNING_TRUNCATED as u32 {
                saw_truncated = true;
            }
        }
        assert!(saw_truncated);

        // Different geometry and comments clear prior warnings.
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, cs.0, grey.as_ptr(), grey.len()),
            PNJ2K_OK
        );
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
        assert_eq!(pnj2k_codestream_info(cs.0, &raw mut inf), PNJ2K_OK);
        assert_eq!((inf.width, inf.height, inf.components), (8, 8, 1));
        assert_eq!(pnj2k_codestream_comment_count(cs.0), 1);

        // Failure leaves the codestream as it was.
        let bad = b"not jpeg2000";
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, cs.0, bad.as_ptr(), bad.len()),
            PNJ2K_NOT_JPEG2000
        );
        assert_ne!(dec.error(), "");
        assert_eq!(pnj2k_codestream_info(cs.0, &raw mut inf), PNJ2K_OK);
        assert_eq!((inf.width, inf.height, inf.components), (8, 8, 1));
        let mut grey_out = [0u8; 64];
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_codestream_decode(dec.0, cs.0, grey.as_ptr(), grey.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(grey_out.iter().all(|&v| v == 128));

        // The original parse's mode and limits hold for parse_again.
        let mut pp = parse_params();
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        pp.max_components = 1;
        let mut strict_ptr = null_mut();
        assert_eq!(
            pnj2k_codestream_parse(
                dec.0,
                grey.as_ptr(),
                grey.len(),
                &raw const pp,
                &raw mut strict_ptr
            ),
            PNJ2K_OK
        );
        let strict_cs = Cs(strict_ptr);
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, strict_cs.0, a.as_ptr(), a.len()),
            PNJ2K_LIMIT_EXCEEDED
        );
        let short_grey = &grey[..grey.len() - 4];
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, strict_cs.0, short_grey.as_ptr(), short_grey.len()),
            PNJ2K_STRICT
        );
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, strict_cs.0, grey.as_ptr(), grey.len()),
            PNJ2K_OK
        );

        // A codestream opened with parse_main_header can be parsed again too.
        let mut mh_ptr = null_mut();
        assert_eq!(
            pnj2k_codestream_parse_main_header(dec.0, a.as_ptr(), a.len(), null(), &raw mut mh_ptr),
            PNJ2K_OK
        );
        let mh_cs = Cs(mh_ptr);
        assert_eq!(
            pnj2k_codestream_parse_again(dec.0, mh_cs.0, b.as_ptr(), b.len()),
            PNJ2K_OK
        );
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_codestream_decode(dec.0, mh_cs.0, b.as_ptr(), b.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(out.iter().all(|&v| v.abs_diff(200) <= 2));
    }
}

#[test]
fn one_shot_decodes_reuse_codestream() {
    let encode_rgb = |val: u8| {
        let px = vec![val; 16 * 16 * 3];
        let enc = Enc::new();
        let mut buf = buffer();
        // SAFETY: valid encoder, source and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &raw mut buf) };
        assert_eq!(s, PNJ2K_OK, "{}", enc.error());
        let out = contents(&buf);
        // SAFETY: the buffer an encode filled, freed once.
        unsafe { pnj2k_buffer_free(&raw mut buf) };
        out
    };
    let a = encode_rgb(30);
    let b = encode_rgb(210);
    let grey = sample(1);
    let cut = &b[..b.len() - 4];
    let dec = Dec::new();
    let mut out = [0u8; 16 * 16 * 3];
    // SAFETY: valid decoder, data, params and output buffers.
    unsafe {
        // Sequential decodes sharing a main header, then another shape, then a
        // failure, then back to the first shape.
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, a.as_ptr(), a.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(out.iter().all(|&v| v.abs_diff(30) <= 2));
        assert_eq!(dec.state().reuse_count(), 0);
        assert!(dec.state().has_cached_codestream());

        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, b.as_ptr(), b.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(out.iter().all(|&v| v.abs_diff(210) <= 2));
        assert_eq!(dec.state().reuse_count(), 1);

        let mut grey_out = [0u8; 64];
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_decode(dec.0, grey.as_ptr(), grey.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(grey_out.iter().all(|&v| v == 128));
        assert_eq!(dec.state().reuse_count(), 2);

        // Non-raw failure does not take or evict the kept codestream.
        let bad = b"not jpeg2000";
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, bad.as_ptr(), bad.len(), null(), &raw mut img),
            PNJ2K_NOT_JPEG2000
        );
        assert_eq!(dec.state().reuse_count(), 2);
        assert!(dec.state().has_cached_codestream());

        // Truncated raw input enters parse_again, fails, and puts the kept
        // codestream back for later decodes.
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, a.as_ptr(), 4, null(), &raw mut img),
            PNJ2K_TRUNCATED
        );
        assert_eq!(dec.state().reuse_count(), 3);
        assert!(dec.state().has_cached_codestream());

        // Changed limits and mode are respected rather than taking the kept parse's.
        let mut pp_limit = parse_params();
        pp_limit.max_components = 1;
        let mut dp = params();
        dp.parse = &raw const pp_limit;
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, b.as_ptr(), b.len(), &raw const dp, &raw mut img),
            PNJ2K_LIMIT_EXCEEDED
        );
        assert_eq!(dec.state().reuse_count(), 3);
        let mut pp_strict = parse_params();
        pp_strict.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        dp.parse = &raw const pp_strict;
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, cut.as_ptr(), cut.len(), &raw const dp, &raw mut img),
            PNJ2K_STRICT
        );
        assert_eq!(dec.state().reuse_count(), 3);
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, cut.as_ptr(), cut.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert_eq!(dec.state().reuse_count(), 4);

        // One-shot plane decodes share the same path.
        let mut planes = null_mut();
        assert_eq!(
            pnj2k_decode_planes(dec.0, a.as_ptr(), a.len(), null(), &raw mut planes),
            PNJ2K_OK
        );
        assert_eq!(dec.state().reuse_count(), 5);
        let mut pl = plane();
        assert_eq!(pnj2k_planes_get(planes, 0, &raw mut pl), PNJ2K_OK);
        let samples = std::slice::from_raw_parts(pl.samples.cast::<i32>(), 16 * 16);
        assert!(samples.iter().all(|&v| (v - 30).abs() <= 2));
        pnj2k_planes_free(planes);

        assert_eq!(
            pnj2k_decode_planes(dec.0, b.as_ptr(), b.len(), null(), &raw mut planes),
            PNJ2K_OK
        );
        assert_eq!(dec.state().reuse_count(), 6);
        assert_eq!(pnj2k_planes_get(planes, 0, &raw mut pl), PNJ2K_OK);
        let samples = std::slice::from_raw_parts(pl.samples.cast::<i32>(), 16 * 16);
        assert!(samples.iter().all(|&v| (v - 210).abs() <= 2));
        pnj2k_planes_free(planes);

        // An occasional JP2 decode (valid or failing request) neither evicts a
        // warm raw codestream nor leaves a JP2 parse cached on a fresh decoder.
        assert!(dec.state().has_cached_codestream());
        let jp2 = jp2_file(&[], &grey);
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_decode(dec.0, jp2.as_ptr(), jp2.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(grey_out.iter().all(|&v| v == 128));
        assert_eq!(dec.state().reuse_count(), 6);
        assert!(dec.state().has_cached_codestream());

        let mut bad_req = params();
        bad_req.first_component = 65536;
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_decode(
                dec.0,
                jp2.as_ptr(),
                jp2.len(),
                &raw const bad_req,
                &raw mut img
            ),
            PNJ2K_INVALID_REQUEST
        );
        assert_eq!(dec.state().reuse_count(), 6);
        assert!(dec.state().has_cached_codestream());

        // The warm raw codestream is still reused after JP2 decodes.
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_decode(dec.0, a.as_ptr(), a.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert_eq!(dec.state().reuse_count(), 7);

        let fresh = Dec::new();
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_decode(fresh.0, jp2.as_ptr(), jp2.len(), null(), &raw mut img),
            PNJ2K_OK
        );
        assert!(!fresh.state().has_cached_codestream());
        let mut img = image(&mut grey_out);
        assert_eq!(
            pnj2k_decode(
                fresh.0,
                jp2.as_ptr(),
                jp2.len(),
                &raw const bad_req,
                &raw mut img
            ),
            PNJ2K_INVALID_REQUEST
        );
        assert!(!fresh.state().has_cached_codestream());
    }
}

/// A main header alone, which `pnj2k_codestream_parse` refuses as
/// truncated, parses alone as a codestream of no tile-part: its image info
/// and decode are those of the sample's image, mid-grey, with the
/// truncation warned of, and extended over the whole data it is the
/// codestream a parse gives. Strict mode refuses it, and data that ends
/// before QCD is whole is truncated.
#[test]
fn a_main_header_parses_alone() {
    let data = sample(3);
    let sot = data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
    let header = &data[..sot];
    let dec = Dec::new();
    let mut out = null_mut();
    let p = params();
    // SAFETY: valid decoder, data, params, out pointers and image.
    unsafe {
        let s = pnj2k_codestream_parse(dec.0, header.as_ptr(), sot, null(), &raw mut out);
        assert_eq!((s, out), (PNJ2K_TRUNCATED, null_mut()));
        let s =
            pnj2k_codestream_parse_main_header(dec.0, header.as_ptr(), sot, null(), &raw mut out);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let cs = Cs(out);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        let mut w = warning();
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        let truncated = pnj2k_warning_kind::PNJ2K_WARNING_TRUNCATED as u32;
        assert_eq!(w.kind, truncated);
        assert_eq!(pnj2k_codestream_comment_count(cs.0), 1);

        let mut img = owned_image();
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.width, img.height, img.size), (8, 8, 8 * 8 * 3));
        let mut buf = [0u8; 8 * 8 * 3];
        img.pixels = buf.as_mut_ptr();
        let s = pnj2k_codestream_decode(
            dec.0,
            cs.0,
            header.as_ptr(),
            sot,
            &raw const p,
            &raw mut img,
        );
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert!(buf.iter().all(|&v| v == 128));
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(w.kind, truncated);

        let s = pnj2k_codestream_extend(dec.0, cs.0, data.as_ptr(), data.len());
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
        let mut r = reach();
        let s = pnj2k_codestream_reach(dec.0, cs.0, data.as_ptr(), data.len(), &raw mut r);
        assert_eq!(s, PNJ2K_OK);
        assert!(r.complete);

        let mut pp = parse_params();
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        let s = pnj2k_codestream_parse_main_header(
            dec.0,
            header.as_ptr(),
            sot,
            &raw const pp,
            &raw mut out,
        );
        assert_eq!((s, out), (PNJ2K_STRICT, null_mut()));
        // The data ends inside COD, at bytes 51 to 64.
        let s = pnj2k_codestream_parse_main_header(dec.0, data.as_ptr(), 60, null(), &raw mut out);
        assert_eq!((s, out), (PNJ2K_TRUNCATED, null_mut()));
    }
}

#[test]
fn image_info_gives_the_buffer_a_decode_needs() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let mut p = params();
    p.reduce = 1;
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_RGB16 as u32;
    let mut img = owned_image();
    // SAFETY: valid decoder, codestream, params and image.
    unsafe {
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(
            (img.width, img.height, img.stride, img.size),
            (4, 4, 24, 96)
        );
        assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGB16 as u32);
        assert!(img.pixels.is_null());
        img.stride = 32;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!((img.stride, img.size), (32, 3 * 32 + 24));
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY8 as u32;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_REQUEST);
    }
}

#[test]
fn planes_hold_each_component() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let mut planes = null_mut();
    let mut pl = plane();
    let mut p = params();
    p.first_component = 1;
    // SAFETY: valid decoder, codestream, data, params and planes.
    unsafe {
        let s = pnj2k_codestream_decode_planes(
            dec.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_planes_count(planes), 2);
        assert_eq!(pnj2k_planes_get(planes, 1, &raw mut pl), PNJ2K_OK);
        assert_eq!(
            (pl.width, pl.height, pl.stride, pl.precision),
            (8, 8, 32, 8)
        );
        assert_eq!(pl.sample_type, pnj2k_sample_type::PNJ2K_SAMPLES_I32 as u32);
        let s = std::slice::from_raw_parts(pl.samples.cast::<i32>(), 64);
        assert!(s.iter().all(|&v| v == 128));
        assert_eq!(
            pnj2k_planes_get(planes, 2, &raw mut pl),
            PNJ2K_INVALID_ARGUMENT
        );
        pnj2k_planes_free(planes);

        p.flags = PNJ2K_FLOAT_PLANES;
        let s = pnj2k_decode_planes(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_planes_get(planes, 0, &raw mut pl), PNJ2K_OK);
        assert_eq!(pl.sample_type, pnj2k_sample_type::PNJ2K_SAMPLES_F32 as u32);
        assert_eq!(pl.samples.cast::<f32>().as_ref(), Some(&128.0));
        pnj2k_planes_free(planes);
    }
}

/// What only pixels have is refused of planes, and the other way round, by
/// a decode and by the image info that says what it would give.
#[test]
fn options_a_decode_cannot_honour_are_refused() {
    let data = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let (at, len) = (data.as_ptr(), data.len());
    let mut p = params();
    // SAFETY: valid decoder, codestream, data, params, images and planes.
    unsafe {
        for (format, flags) in [
            (pnj2k_pixel_format::PNJ2K_FORMAT_RGB8 as u32, 0),
            (0, PNJ2K_FLIP_ROWS),
            (0, PNJ2K_SRGB),
        ] {
            (p.format, p.flags) = (format, flags);
            let mut planes = null_mut();
            let s = pnj2k_decode_planes(dec.0, at, len, &raw const p, &raw mut planes);
            assert_eq!(s, PNJ2K_INVALID_REQUEST, "{format}, {flags}");
            assert!(planes.is_null());
            let p = &raw const p;
            let s = pnj2k_codestream_decode_planes(dec.0, cs.0, at, len, p, &raw mut planes);
            assert_eq!(s, PNJ2K_INVALID_REQUEST, "{format}, {flags}");
            assert!(planes.is_null());
        }
        (p.format, p.flags) = (0, PNJ2K_FLOAT_PLANES);
        let mut buf = [0u8; 192];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, at, len, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_REQUEST, "{}", dec.error());
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_INVALID_REQUEST, "{}", dec.error());
    }
}

/// Any number of threads decode from one codestream at once, each with a
/// decoder of its own.
#[test]
fn threads_decode_from_one_codestream_at_once() {
    let data = sample(1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let shared = cs.0 as usize;
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let data = &data;
            scope.spawn(move || {
                let own = Dec::new();
                for _ in 0..20 {
                    let mut px = [0u8; 64];
                    let mut img = image(&mut px);
                    // SAFETY: a live codestream no thread extends, this
                    // thread's decoder, valid data and image.
                    let s = unsafe {
                        pnj2k_codestream_decode(
                            own.0,
                            shared as *const pnj2k_codestream,
                            data.as_ptr(),
                            data.len(),
                            null(),
                            &raw mut img,
                        )
                    };
                    assert_eq!(s, PNJ2K_OK, "{}", own.error());
                    assert!(px.iter().all(|&v| v == 128));
                }
            });
        }
    });
}

/// `deallocate` runs on whichever thread frees, not the one that decoded.
#[test]
fn deallocate_runs_on_the_freeing_thread() {
    static FREED_ON: Mutex<Vec<std::thread::ThreadId>> = Mutex::new(Vec::new());
    unsafe extern "C" fn noting_free(
        user: *mut c_void,
        ptr: *mut c_void,
        size: usize,
        align: usize,
    ) {
        FREED_ON.lock().unwrap().push(std::thread::current().id());
        // SAFETY: as `counting_free`'s contract.
        unsafe { counting_free(user, ptr, size, align) };
    }
    let data = sample(1);
    let c = Counting::default();
    let a = pnj2k_allocator {
        deallocate: Some(noting_free),
        ..allocator(&c)
    };
    let mut planes = null_mut();
    // SAFETY: valid allocator, decoder, data and out pointer.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &raw mut planes);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    };
    let handed = planes as usize;
    let freer = std::thread::spawn(move || {
        // SAFETY: planes from a decode, freed once, on this thread.
        unsafe { pnj2k_planes_free(handed as *mut pnj2k_planes) };
        std::thread::current().id()
    })
    .join()
    .unwrap();
    assert_ne!(freer, std::thread::current().id());
    assert_eq!(*FREED_ON.lock().unwrap(), [freer]);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

#[test]
fn planes_from_a_callers_allocator_are_copied_and_given_back() {
    let data = sample(3);
    let c = Counting::default();
    let a = allocator(&c);
    let mut planes = null_mut();
    let mut pl = plane();
    // SAFETY: valid allocator, data and planes.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &raw mut planes);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 3);
        assert_eq!(c.live.load(Ordering::Relaxed), 3 * 64 * 4);
        drop(dec);
        assert_eq!(pnj2k_planes_get(planes, 2, &raw mut pl), PNJ2K_OK);
        assert_eq!(pl.samples.cast::<i32>().as_ref(), Some(&128));
        pnj2k_planes_free(planes);
        assert_eq!(c.frees.load(Ordering::Relaxed), 3);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn decodes_need_the_data_parsed() {
    let data = sample(1);
    let other = sample(3);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let mut buf = [0u8; 256];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, codestream, data and image.
    let s = unsafe {
        pnj2k_codestream_decode(
            dec.0,
            cs.0,
            other.as_ptr(),
            other.len(),
            null(),
            &raw mut img,
        )
    };
    assert_eq!(s, PNJ2K_DATA_MISMATCH);
    assert!(dec.error().contains("not the data"), "{}", dec.error());
}

/// Arms the hook, makes the call, and checks it returned `PNJ2K_INTERNAL`.
macro_rules! panics {
    ($name:literal, $call:expr) => {{
        hook::arm();
        // SAFETY: the tests pass valid pointers; the hook panics before any
        // is used.
        let status = unsafe { $call };
        assert_eq!(status, PNJ2K_INTERNAL, $name);
    }};
}

/// Each entry point of the decoder's side, with a panic raised inside its
/// guard: it returns `PNJ2K_INTERNAL`, keeps the message where it takes a
/// decoder, and the decoder works afterwards. A constructor returns NULL,
/// a free frees nothing, and an entry point that only reads or sets a
/// field runs no guard. (`encoder_panics_are_caught_at_the_boundary` has
/// the encoder's side; `every_function_the_header_declares_is_tested`
/// holds the two lists to the header.)
#[test]
fn panics_are_caught_at_the_boundary() {
    let data = sample(3);
    let (p, n) = (data.as_ptr(), data.len());
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let (d, c) = (dec.0, cs.0);
    let mut buf = [0u8; 256];
    let mut planes = null_mut();
    let mut out_cs = null_mut();
    let mut comp = component();
    let mut com = comment();
    panics!("probe", pnj2k_probe(p, n, &mut info()));
    panics!(
        "probe_with_limits",
        pnj2k_probe_with_limits(p, n, null(), &mut info())
    );
    panics!(
        "decode",
        pnj2k_decode(d, p, n, null(), &mut image(&mut buf))
    );
    panics!(
        "decode_planes",
        pnj2k_decode_planes(d, p, n, null(), &raw mut planes)
    );
    panics!(
        "parse",
        pnj2k_codestream_parse(d, p, n, null(), &raw mut out_cs)
    );
    panics!(
        "parse_main_header",
        pnj2k_codestream_parse_main_header(d, p, n, null(), &raw mut out_cs)
    );
    panics!("extend", pnj2k_codestream_extend(d, c, p, n));
    panics!("parse_again", pnj2k_codestream_parse_again(d, c, p, n));
    let stream = Streamed::new(null());
    panics!("stream_update", pnj2k_stream_update(d, stream.0, p, n));
    // The stream is as it was, and takes the data the next time.
    assert_eq!(stream.at(), (0, 0, false));
    assert_eq!(stream.update(&dec, &data), PNJ2K_OK);
    panics!("info", pnj2k_codestream_info(c, &mut info()));
    panics!("component", pnj2k_codestream_component(c, 0, &raw mut comp));
    panics!("comment", pnj2k_codestream_comment(c, 0, &raw mut com));
    panics!("reach", pnj2k_codestream_reach(d, c, p, n, &mut reach()));
    panics!(
        "layer_ends",
        pnj2k_codestream_layer_ends(d, c, p, n, null_mut(), 0, &mut 0)
    );
    panics!(
        "image_info",
        pnj2k_codestream_image_info(d, c, null(), &mut owned_image())
    );
    panics!(
        "cs_decode",
        pnj2k_codestream_decode(d, c, p, n, null(), &mut image(&mut buf))
    );
    panics!(
        "cs_planes",
        pnj2k_codestream_decode_planes(d, c, p, n, null(), &raw mut planes)
    );
    panics!("warning", pnj2k_decoder_warning(d, 0, &mut warning()));
    panics!("decoder_reach", pnj2k_decoder_reach(d, &mut reach()));
    panics!("planes_get", pnj2k_planes_get(null(), 0, &mut plane()));
    assert!(planes.is_null() && out_cs.is_null());
    let message = dec.error();
    assert!(message.starts_with("internal error"), "{message}");
    assert!(message.contains("the test hook's panic"), "{message}");

    // The decoder decodes again after a panic.
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, data and image.
    let s = unsafe { pnj2k_decode(d, p, n, null(), &raw mut img) };
    assert_eq!(s, PNJ2K_OK);
    assert!(buf[..192].iter().all(|&v| v == 128));

    // Entry points with no status return their failure value, or nothing.
    hook::arm();
    // SAFETY: NULL asks for the system allocator.
    assert!(unsafe { pnj2k_decoder_new(null()) }.is_null());
    hook::arm();
    assert!(pnj2k_cancel_new().is_null());
    hook::arm();
    assert!(pnj2k_pool_new(2).is_null());
    hook::arm();
    // SAFETY: NULL asks for the defaults.
    assert!(unsafe { pnj2k_stream_new(null()) }.is_null());
    hook::arm();
    // SAFETY: a live codestream.
    assert_eq!(unsafe { pnj2k_codestream_reduce_for(c, 1, 1) }, 0);
    hook::arm();
    // SAFETY: a live stream, which the hook stops before it is reset.
    unsafe { pnj2k_stream_reset(stream.0) };
    assert_eq!(stream.at(), (2, n, true));
    hook::arm();
    // SAFETY: NULL is ignored; the hook panics first anyway.
    unsafe { pnj2k_image_free(&mut owned_image()) };

    // A free that panics frees nothing: what it was given still works, and
    // the next free frees it.
    // SAFETY: each object is made here and freed once, by the second free:
    // the hook stops the first before it frees.
    unsafe {
        let mut parsed = null_mut();
        let s = pnj2k_codestream_parse(d, p, n, null(), &raw mut parsed);
        assert_eq!(s, PNJ2K_OK);
        hook::arm();
        pnj2k_codestream_free(parsed);
        assert_eq!(pnj2k_codestream_info(parsed, &mut info()), PNJ2K_OK);
        pnj2k_codestream_free(parsed);

        let kept = pnj2k_stream_new(null());
        hook::arm();
        pnj2k_stream_free(kept);
        assert_eq!(pnj2k_stream_update(d, kept, p, n), PNJ2K_OK);
        pnj2k_stream_free(kept);

        let s = pnj2k_decode_planes(d, p, n, null(), &raw mut planes);
        assert_eq!(s, PNJ2K_OK);
        hook::arm();
        pnj2k_planes_free(planes);
        assert_eq!(pnj2k_planes_count(planes), 3);
        pnj2k_planes_free(planes);

        let token = pnj2k_cancel_new();
        hook::arm();
        pnj2k_cancel_free(token);
        pnj2k_cancel_raise(token);
        assert!(pnj2k_cancel_is_raised(token));
        pnj2k_cancel_free(token);

        let pool = pnj2k_pool_new(1);
        hook::arm();
        pnj2k_pool_free(pool);
        assert_eq!(pnj2k_pool_threads(pool), 1);
        pnj2k_pool_free(pool);

        let other = pnj2k_decoder_new(null());
        hook::arm();
        pnj2k_decoder_free(other);
        let s = pnj2k_decode(other, p, n, null(), &mut image(&mut buf));
        assert_eq!(s, PNJ2K_OK);
        pnj2k_decoder_free(other);
    };

    // Entry points that only read or set a field run no guard, and so
    // nothing in them the hook could stop: it is still armed after them.
    hook::arm();
    // SAFETY: the decoder and codestream above, or NULL where it is taken.
    unsafe {
        let _ = pnj2k_abi_version();
        let _ = pnj2k_version();
        let _ = pnj2k_version_string();
        let _ = pnj2k_status_message(PNJ2K_OK);
        let _ = pnj2k_codestream_comment_count(c);
        let _ = pnj2k_stream_get_state(stream.0);
        let _ = pnj2k_stream_parsed_len(stream.0);
        let _ = pnj2k_stream_codestream(stream.0);
        let _ = pnj2k_decoder_warning_count(d);
        let _ = pnj2k_decoder_last_error(d);
        let _ = pnj2k_encoder_last_error(null());
        let _ = pnj2k_planes_count(null());
        let _ = pnj2k_pool_threads(null());
        pnj2k_cancel_raise(null());
        pnj2k_cancel_reset(null());
        let _ = pnj2k_cancel_is_raised(null());
    }
    assert!(
        hook::disarm(),
        "an entry point that reads a field ran a guard"
    );
}

/// A panic in the middle of a decode's work, once the library has begun
/// it and hands its pool jobs, is caught at the boundary: the decoder is
/// reset, and it, the codestream and the pool decode again as they did,
/// and the codestream extends. (`codestream::tests::
/// a_panic_inside_extend_keeps_the_headers_it_had` panics inside an
/// extension's work, which runs on no pool.)
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn a_panic_inside_a_decode_leaves_what_it_ran_on_usable() {
    // Busy pixels, so that half the codestream still codes bytes enough
    // for the decode to spread over the pool: a smooth image's tile is
    // decoded on the caller's thread, which hands the pool nothing.
    let (w, h) = (128u32, 128u32);
    let mut state = 0x2545_f491_u32;
    let px: Vec<u8> = (0..w * h * 3)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: the buffer an encode filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    let half = &bytes[..bytes.len() / 2];
    let pool = Pool::new(2, false);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, half);
    let mut p = params();
    p.pool = pool.0;
    let decode = |data: &[u8]| {
        let mut out = vec![0u8; (w * h * 3) as usize];
        let mut img = image(&mut out);
        // SAFETY: valid decoder, codestream, data, params and image.
        let s = unsafe {
            pnj2k_codestream_decode(
                dec.0,
                cs.0,
                data.as_ptr(),
                data.len(),
                &raw const p,
                &raw mut img,
            )
        };
        (s, out)
    };
    let (s, before) = decode(half);
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    hook::arm_inside();
    assert_eq!(decode(half).0, PNJ2K_INTERNAL);
    assert!(dec.error().contains("inside a decode"), "{}", dec.error());
    assert_eq!(decode(half), (PNJ2K_OK, before));
    // SAFETY: valid decoder, codestream and data.
    let s = unsafe { pnj2k_codestream_extend(dec.0, cs.0, bytes.as_ptr(), bytes.len()) };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    let fresh = Dec::new();
    let mut whole = vec![0u8; (w * h * 3) as usize];
    // SAFETY: valid decoder, data and image.
    let s = unsafe {
        pnj2k_decode(
            fresh.0,
            bytes.as_ptr(),
            bytes.len(),
            null(),
            &mut image(&mut whole),
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", fresh.error());
    assert_eq!(decode(&bytes), (PNJ2K_OK, whole));
}

/// A planes copy into the caller's allocator that fails part way gives
/// back what it took.
#[test]
fn a_planes_copy_that_fails_part_way_gives_back_what_it_took() {
    /// Refuses the second allocation.
    unsafe extern "C" fn second_fails(user: *mut c_void, size: usize, align: usize) -> *mut c_void {
        // SAFETY: the test passes a `Counting`.
        let c = unsafe { &*user.cast::<Counting>() };
        if c.allocs.load(Ordering::Relaxed) == 1 {
            return null_mut();
        }
        // SAFETY: as `counting_alloc`'s contract.
        unsafe { counting_alloc(user, size, align) }
    }
    let data = sample(3);
    let c = Counting::default();
    let mut a = allocator(&c);
    a.allocate = Some(second_fails);
    let mut planes = null_mut();
    // SAFETY: valid allocator, data and planes.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &raw mut planes);
        assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
        assert!(planes.is_null());
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// An encoder freed when the test ends.
struct Enc(*mut pnj2k_encoder);

impl Enc {
    fn new() -> Self {
        // SAFETY: NULL asks for the system allocator.
        Self(unsafe { pnj2k_encoder_new(null()) })
    }

    fn error(&self) -> String {
        // SAFETY: a live encoder; the string is read before the next call.
        unsafe { CStr::from_ptr(pnj2k_encoder_last_error(self.0)) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Enc {
    fn drop(&mut self) {
        // SAFETY: made by `pnj2k_encoder_new`, freed once.
        unsafe { pnj2k_encoder_free(self.0) };
    }
}

/// A gradient of `w` by `h` RGB pixels, with an alpha channel where `alpha`.
fn gradient(w: u32, h: u32, alpha: bool) -> Vec<u8> {
    let n = if alpha { 4 } else { 3 };
    let mut px = Vec::with_capacity((w * h * n) as usize);
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&[
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                ((x + y) % 256) as u8,
            ]);
            if alpha {
                px.push(if x < w / 2 { 255 } else { 0 });
            }
        }
    }
    px
}

fn source(px: &[u8], w: u32, h: u32, channels: u32) -> pnj2k_source {
    pnj2k_source {
        struct_size: size_of::<pnj2k_source>(),
        pixels: px.as_ptr(),
        size: px.len(),
        stride: 0,
        width: w,
        height: h,
        channels,
        bits: 0,
    }
}

/// Encode parameters of the Second Life preset, as the encode tests
/// written before Part 1's defaults were the zeroed struct's take them.
fn encode_params() -> pnj2k_encode_params {
    pnj2k_encode_params {
        struct_size: size_of::<pnj2k_encode_params>(),
        comment: null(),
        flags: 0,
        content: 0,
        weighting: 0,
        pixels_per_degree: 0.0,
        resize_width: 0,
        resize_height: 0,
        rate: 0.0,
        quality_cap: 0.0,
        preset: pnj2k_preset::PNJ2K_PRESET_SECOND_LIFE as u32,
        threads: 0,
        codestream: null(),
        jp2: null(),
        pool: null(),
    }
}

fn buffer() -> pnj2k_buffer {
    pnj2k_buffer {
        struct_size: size_of::<pnj2k_buffer>(),
        data: null_mut(),
        len: 0,
        capacity: 0,
        release: None,
        release_user: null_mut(),
    }
}

/// The bytes of an encode's buffer.
fn contents(buf: &pnj2k_buffer) -> Vec<u8> {
    // SAFETY: an encode filled `buf` with `len` bytes at `data`.
    unsafe { std::slice::from_raw_parts(buf.data, buf.len) }.to_vec()
}

/// A decode spread over threads gives the pixels and planes of one on the
/// caller's thread, whether the decoder starts its threads or keeps a pool,
/// and as the thread count changes from one decode to the next.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn threads_decode_as_the_callers_thread_does() {
    let (w, h) = (300u32, 200u32);
    let px = gradient(w, h, false);
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    let dec = Dec::new();
    let decode = |threads: u32, reduce: u32| {
        let mut p = params();
        (p.threads, p.reduce) = (threads, reduce);
        let mut out = vec![0u8; (w * h * 3) as usize];
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s = unsafe {
            pnj2k_decode(
                dec.0,
                bytes.as_ptr(),
                bytes.len(),
                &raw const p,
                &raw mut img,
            )
        };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let mut planes = null_mut();
        // SAFETY: valid decoder, data, params and out pointer.
        let s = unsafe {
            pnj2k_decode_planes(
                dec.0,
                bytes.as_ptr(),
                bytes.len(),
                &raw const p,
                &raw mut planes,
            )
        };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        // SAFETY: planes from the decode, freed once.
        let first = unsafe {
            let mut plane = plane();
            pnj2k_planes_get(planes, 0, &raw mut plane);
            let n = plane.width as usize * plane.height as usize;
            let samples = std::slice::from_raw_parts(plane.samples.cast::<i32>(), n).to_vec();
            pnj2k_planes_free(planes);
            samples
        };
        (out, first)
    };
    for reduce in [0, 1, 3] {
        let alone = decode(0, reduce);
        for threads in [4, 2, 4, 1, 3] {
            assert!(
                decode(threads, reduce) == alone,
                "{threads} threads, reduce {reduce}"
            );
        }
    }
}

/// A pool, freed when dropped.
struct Pool(*mut pnj2k_pool);

impl Pool {
    /// A pool of `threads` threads, kept where `keep` is set and the crate
    /// has its `parallel` feature, and otherwise lent: what
    /// `pnj2k_pool_new` makes, but on a machine of any size.
    fn new(threads: usize, keep: bool) -> Self {
        Self(Box::into_raw(Box::new(pnj2k_pool::new(threads, keep))))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: a pool from `Box::into_raw` that no decode is using,
        // freed once.
        unsafe { pnj2k_pool_free(self.0) };
    }
}

/// A gradient of `w` by `h` RGB pixels, encoded with the defaults.
fn encoded_gradient(w: u32, h: u32) -> Vec<u8> {
    let px = gradient(w, h, false);
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    bytes
}

/// The status and the `len` bytes of pixels of a decode of `bytes` as `p`
/// asks.
fn decode_pixels(
    dec: &Dec,
    bytes: &[u8],
    p: &pnj2k_decode_params,
    len: usize,
) -> (pnj2k_status, Vec<u8>) {
    let mut out = vec![0u8; len];
    let mut img = image(&mut out);
    // SAFETY: valid decoder, data, params and image.
    let s = unsafe { pnj2k_decode(dec.0, bytes.as_ptr(), bytes.len(), p, &raw mut img) };
    (s, out)
}

/// A pool is made of as many threads as it is asked for, of the machine's
/// for 0 and never of more, and a NULL pool has none.
#[test]
fn a_pool_has_the_threads_it_is_asked_for() {
    let most = std::thread::available_parallelism().map_or(1, usize::from) as u32;
    for (asked, threads) in [(0, most), (1, 1), (2, most.min(2)), (u32::MAX, most)] {
        let pool = Pool(pnj2k_pool_new(asked));
        assert!(!pool.0.is_null());
        // SAFETY: a live pool.
        assert_eq!(unsafe { pnj2k_pool_threads(pool.0) }, threads, "{asked}");
    }
    // SAFETY: NULL has no threads, and freeing it does nothing.
    unsafe {
        assert_eq!(pnj2k_pool_threads(null()), 0);
        pnj2k_pool_free(null_mut());
    }
}

/// A decode on a pool gives the pixels and planes of one on the caller's
/// thread, whatever the pool's size, however many of its threads the decode
/// asks for, and whether the pool keeps its threads or lends them.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn a_pool_decodes_as_the_callers_thread_does() {
    let (w, h) = (300u32, 200u32);
    let bytes = encoded_gradient(w, h);
    let len = (w * h * 3) as usize;
    let dec = Dec::new();
    let (s, alone) = decode_pixels(&dec, &bytes, &params(), len);
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    let planes_of = |p: &pnj2k_decode_params| {
        let mut planes = null_mut();
        // SAFETY: valid decoder, data, params and out pointer; the planes
        // are freed once.
        unsafe {
            let s = pnj2k_decode_planes(dec.0, bytes.as_ptr(), bytes.len(), p, &raw mut planes);
            assert_eq!(s, PNJ2K_OK, "{}", dec.error());
            let mut plane = plane();
            pnj2k_planes_get(planes, 0, &raw mut plane);
            let n = plane.width as usize * plane.height as usize;
            let samples = std::slice::from_raw_parts(plane.samples.cast::<i32>(), n).to_vec();
            pnj2k_planes_free(planes);
            samples
        }
    };
    let first = planes_of(&params());
    for keep in [true, false] {
        for size in [1, 2, 4] {
            let pool = Pool::new(size, keep);
            for threads in [0, 1, 2, 3, 16] {
                let mut p = params();
                (p.pool, p.threads) = (pool.0.cast_const(), threads);
                let (s, pixels) = decode_pixels(&dec, &bytes, &p, len);
                assert_eq!(s, PNJ2K_OK, "{}", dec.error());
                let what = format!("a pool of {size}, kept {keep}, {threads} threads");
                assert!(pixels == alone, "{what}");
                assert!(planes_of(&p) == first, "{what}");
            }
        }
    }
    // A program built before the field passes a struct without it.
    let mut p = params();
    p.threads = 2;
    p.struct_size = 72;
    let (s, pixels) = decode_pixels(&dec, &bytes, &p, len);
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert!(pixels == alone, "a struct of 72 bytes");
}

/// An encode spread over threads, the encoder's own or a pool's, kept or
/// lent, gives the bytes of one on the caller's thread: of 8-bit rows, of
/// rows of `uint16_t` and of planar components, lossy and lossless. So
/// does one whose struct is of the size it had before it named a pool.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn threads_encode_as_the_callers_thread_does() {
    let (w, h) = (320u32, 256u32);
    let px = gradient(w, h, true);
    let deep: Vec<u16> = px.iter().map(|&v| u16::from(v) * 16 + 5).collect();
    let rows = source(&px, w, h, 4);
    let mut rows16 = source(&[], w, h, 4);
    rows16.pixels = deep.as_ptr().cast();
    rows16.size = size_of_val(&*deep);
    rows16.bits = 12;
    let plane = |c: usize| -> Vec<u8> { px.iter().skip(c).step_by(4).copied().collect() };
    let planes = [plane(0), plane(1), plane(2)];
    let sources: Vec<pnj2k_component_source> = planes
        .iter()
        .map(|samples| {
            // SAFETY: integers and a pointer, each valid as zero.
            let mut c: pnj2k_component_source = unsafe { std::mem::zeroed() };
            c.struct_size = size_of::<pnj2k_component_source>();
            c.samples = samples.as_ptr().cast();
            c.size = samples.len();
            c.stride = w as usize;
            (c.width, c.height, c.precision) = (w, h, 8);
            (c.dx, c.dy) = (1, 1);
            c
        })
        .collect();
    // SAFETY: integers and a pointer, each valid as zero.
    let mut components: pnj2k_components = unsafe { std::mem::zeroed() };
    components.struct_size = size_of::<pnj2k_components>();
    (components.width, components.height) = (w, h);
    components.components = sources.as_ptr();
    components.count = sources.len();
    let enc = Enc::new();
    // The three kinds of image, each with the one encoder.
    let encode = |kind: usize, p: &pnj2k_encode_params| {
        let mut buf = buffer();
        // SAFETY: valid encoder, image, params and buffer.
        let s = unsafe {
            match kind {
                0 => pnj2k_encode(enc.0, &raw const rows, p, &raw mut buf),
                1 => pnj2k_encode(enc.0, &raw const rows16, p, &raw mut buf),
                _ => pnj2k_encode_components(enc.0, &raw const components, p, &raw mut buf),
            }
        };
        assert_eq!(s, PNJ2K_OK, "{}", enc.error());
        let bytes = contents(&buf);
        // SAFETY: the buffer the encode filled, freed once.
        unsafe { pnj2k_buffer_free(&raw mut buf) };
        bytes
    };
    for reversible in [false, true] {
        let mut alone = encode_params();
        if reversible {
            alone.flags = PNJ2K_ENCODE_REVERSIBLE;
        }
        for kind in 0..3 {
            let want = encode(kind, &alone);
            let what = format!("image {kind}, reversible {reversible}");
            for threads in [1, 2, 4, 64] {
                let mut p = alone;
                p.threads = threads;
                assert!(encode(kind, &p) == want, "{what}, {threads} threads");
            }
            for keep in [true, false] {
                let pool = Pool::new(3, keep);
                for threads in [0, 1, 2, 16] {
                    let mut p = alone;
                    (p.pool, p.threads) = (pool.0.cast_const(), threads);
                    let on = format!("{what}, a pool kept {keep}, {threads} threads");
                    assert!(encode(kind, &p) == want, "{on}");
                }
            }
            // A program built before the pool passes a struct without it.
            let mut p = alone;
            (p.threads, p.struct_size) = (3, 72);
            assert!(encode(kind, &p) == want, "{what}, a struct of 72 bytes");
        }
    }
}

/// Encoders on more threads than a pool has all encode on it at once, each
/// to the bytes of an encode alone.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn encoders_on_many_threads_share_a_pool_of_few() {
    let (w, h) = (256u32, 256u32);
    let px = gradient(w, h, false);
    let src = source(&px, w, h, 3);
    let want = encoded(&src, &encode_params()).unwrap();
    for keep in [true, false] {
        let pool = Pool::new(2, keep);
        let at = pool.0 as usize;
        std::thread::scope(|scope| {
            for caller in 0..6 {
                let (px, want) = (&px, &want);
                scope.spawn(move || {
                    let src = source(px, w, h, 3);
                    let mut p = encode_params();
                    p.pool = at as *const pnj2k_pool;
                    for round in 0..4 {
                        let got = encoded(&src, &p).unwrap();
                        assert!(got == *want, "caller {caller}, round {round}, kept {keep}");
                    }
                });
            }
        });
    }
}

/// Decoders on more threads than a pool has all decode on it at once, each
/// decode ending with its pixels or cancelled, none waiting on another:
/// tokens are raised from other threads while the decodes they cancel run.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn decoders_on_many_threads_share_a_pool_of_few() {
    const CALLERS: usize = 8;
    let (w, h) = (300u32, 200u32);
    let bytes = encoded_gradient(w, h);
    let len = (w * h * 3) as usize;
    let (s, alone) = decode_pixels(&Dec::new(), &bytes, &params(), len);
    assert_eq!(s, PNJ2K_OK);
    let tokens: Vec<usize> = (0..CALLERS).map(|_| pnj2k_cancel_new() as usize).collect();
    for keep in [true, false] {
        let pool = Pool::new(2, keep);
        let shared = pool.0 as usize;
        std::thread::scope(|scope| {
            for caller in 0..CALLERS {
                let (bytes, alone, tokens) = (&bytes, &alone, &tokens);
                scope.spawn(move || {
                    let dec = Dec::new();
                    let own = tokens[caller] as *const pnj2k_cancel;
                    let next = tokens[(caller + 1) % CALLERS] as *const pnj2k_cancel;
                    let mut cancelled = 0;
                    for round in 0..24u32 {
                        let mut p = params();
                        p.pool = shared as *const pnj2k_pool;
                        p.cancel = own;
                        p.threads = [0, 16, 2, 3][round as usize % 4];
                        // SAFETY: live tokens, which any thread may raise.
                        unsafe {
                            match round % 6 {
                                // Cancelled before it starts.
                                5 => pnj2k_cancel_raise(own),
                                // Cancels a neighbour's decode, wherever
                                // that has got to.
                                2 => pnj2k_cancel_raise(next),
                                _ => {}
                            }
                        }
                        let (s, pixels) = decode_pixels(&dec, bytes, &p, len);
                        if s == PNJ2K_CANCELLED {
                            cancelled += 1;
                        } else {
                            assert_eq!(s, PNJ2K_OK, "{}", dec.error());
                            assert!(pixels == *alone, "caller {caller}, round {round}");
                            assert_ne!(round % 6, 5, "a token raised before its decode");
                        }
                        // SAFETY: a live token.
                        unsafe { pnj2k_cancel_reset(own) };
                    }
                    assert!(cancelled >= 4, "caller {caller}: {cancelled} cancelled");
                });
            }
        });
    }
    for token in tokens {
        // SAFETY: tokens from `pnj2k_cancel_new` that no decode is using.
        unsafe { pnj2k_cancel_free(token as *mut pnj2k_cancel) };
    }
}

/// A decode with no flag runs the 9/7 wavelet in fixed point, as a
/// `DecodeRequest` does by default, and with `PNJ2K_FLOATING_POINT` in
/// floating point: each gives the pixels the Rust decoder gives for it, and
/// the two are not the same. The decodes take the first of the Second Life
/// preset's layers, of an image of noise that it leaves coarse: a decode
/// whose data is fine takes floating point either way.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn the_wavelet_is_in_fixed_point_unless_the_flag_asks_for_floating_point() {
    let (w, h) = (96u32, 64u32);
    let px: Vec<u8> = (0..w * h * 3)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let enc = Enc::new();
    let mut buf = buffer();
    let settings = encode_params();
    // SAFETY: valid encoder, source, parameters and buffer.
    let s = unsafe {
        pnj2k_encode(
            enc.0,
            &source(&px, w, h, 3),
            &raw const settings,
            &raw mut buf,
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    let dec = Dec::new();
    let decode = |flags: u32| {
        let mut p = params();
        p.flags = flags;
        p.layers = 1;
        let mut out = vec![0u8; (w * h * 3) as usize];
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s = unsafe {
            pnj2k_decode(
                dec.0,
                bytes.as_ptr(),
                bytes.len(),
                &raw const p,
                &raw mut img,
            )
        };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        out
    };
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient).unwrap();
    let rust = |req: &pnj2k::DecodeRequest<'_>| {
        let image = pnj2k::Decoder::new().decode(&cs, &bytes, req).unwrap();
        image.as_u8().unwrap().to_vec()
    };
    let (fixed, floating) = (decode(0), decode(PNJ2K_FLOATING_POINT));
    assert_eq!(fixed, rust(&pnj2k::DecodeRequest::new().layers(1)));
    assert_eq!(
        floating,
        rust(&pnj2k::DecodeRequest::new().layers(1).fixed_point(false))
    );
    assert_ne!(fixed, floating, "the flag changed nothing");
}

/// A decode of fine data runs the 9/7 wavelet in floating point with or
/// without `PNJ2K_FLOATING_POINT`, as the flag's description lists: Part
/// 1's defaults code every pass of an RGB image of 96 by 80 pixels, no
/// alpha, larger than 32 by 32, at the 9/7's finest steps, and the two
/// decodes give the same pixels, those of the Rust decoder in floating
/// point.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn fine_data_decodes_in_floating_point_without_the_flag() {
    let (w, h) = (96u32, 80u32);
    let px: Vec<u8> = (0..w * h * 3)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let mut settings = encode_params();
    settings.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    let bytes = encoded(&source(&px, w, h, 3), &settings).unwrap();
    let dec = Dec::new();
    let decode = |flags: u32| {
        let mut p = params();
        p.flags = flags;
        let mut out = vec![0u8; (w * h * 3) as usize];
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s = unsafe {
            pnj2k_decode(
                dec.0,
                bytes.as_ptr(),
                bytes.len(),
                &raw const p,
                &raw mut img,
            )
        };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        out
    };
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    let floating = pnj2k::Decoder::new()
        .decode(&cs, &bytes, &pnj2k::DecodeRequest::new().fixed_point(false))
        .unwrap();
    assert_eq!(decode(PNJ2K_FLOATING_POINT), floating.as_u8().unwrap());
    assert_eq!(
        decode(0),
        floating.as_u8().unwrap(),
        "fine data in fixed point"
    );
}

#[test]
fn encodes_decode_back() {
    let (w, h) = (40u32, 24u32);
    let px = gradient(w, h, false);
    let enc = Enc::new();
    let dec = Dec::new();
    let mut p = encode_params();
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    p.comment = c"made by the C API".as_ptr();
    let mut buf = buffer();
    // SAFETY: valid encoder, source, params and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    assert_eq!(enc.error(), "");
    let bytes = contents(&buf);
    let mut out = vec![0u8; (w * h * 3) as usize];
    let mut img = image(&mut out);
    // SAFETY: valid decoder, data and image.
    let s = unsafe { pnj2k_decode(dec.0, bytes.as_ptr(), bytes.len(), null(), &raw mut img) };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert_eq!((img.width, img.height), (w, h));
    assert_eq!(out, px, "lossless");
    let cs = Cs::parse(&dec, &bytes);
    let mut com = comment();
    // SAFETY: valid codestream and comment.
    let s = unsafe { pnj2k_codestream_comment(cs.0, 0, &raw mut com) };
    assert_eq!(s, PNJ2K_OK);
    // SAFETY: the comment's bytes live as long as the codestream.
    let text = unsafe { std::slice::from_raw_parts(com.data, com.len) };
    assert_eq!(text, b"made by the C API");
    // SAFETY: the buffer an encode filled, freed once; freeing again does
    // nothing.
    unsafe {
        pnj2k_buffer_free(&raw mut buf);
        assert!(buf.data.is_null() && buf.release.is_none());
        pnj2k_buffer_free(&raw mut buf);
        pnj2k_buffer_free(null_mut());
    }
}

/// A comment is UTF-8 text, written in Latin-9 as its registration says:
/// text Latin-9 cannot hold is an invalid request, and bytes that are not
/// UTF-8 an invalid argument. Empty text writes no segment, since none
/// holds it (T.800 Table A.43).
#[test]
fn a_comment_is_utf8_written_in_latin_9() {
    let (w, h) = (8u32, 8u32);
    let px = gradient(w, h, false);
    let enc = Enc::new();
    let dec = Dec::new();
    let encode = |text: &CStr, buf: &mut pnj2k_buffer| {
        let mut p = encode_params();
        p.comment = text.as_ptr();
        // SAFETY: valid encoder, source, params and buffer.
        unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), &raw const p, buf) }
    };
    let mut buf = buffer();
    let s = encode(c"caf\xC3\xA9 5 \xE2\x82\xAC", &mut buf);
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let cs = Cs::parse(&dec, &contents(&buf));
    let mut com = comment();
    // SAFETY: valid codestream and comment.
    let s = unsafe { pnj2k_codestream_comment(cs.0, 0, &raw mut com) };
    assert_eq!(s, PNJ2K_OK);
    // SAFETY: the comment's bytes live as long as the codestream.
    let text = unsafe { std::slice::from_raw_parts(com.data, com.len) };
    assert_eq!((com.registration, text), (1, &b"caf\xE9 5 \xA4"[..]));
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(encode(c"\xE6\x97\xA5", &mut buf), PNJ2K_INVALID_REQUEST);
    assert!(enc.error().contains("8859-15"), "{}", enc.error());
    assert_eq!(encode(c"", &mut buf), PNJ2K_OK, "{}", enc.error());
    let empty = Cs::parse(&dec, &contents(&buf));
    // SAFETY: a valid codestream.
    assert_eq!(unsafe { pnj2k_codestream_comment_count(empty.0) }, 0);
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(encode(c"caf\xE9", &mut buf), PNJ2K_INVALID_ARGUMENT);
    assert!(enc.error().contains("UTF-8"), "{}", enc.error());
    assert!(buf.data.is_null());
}

#[test]
fn encode_params_reach_the_encoder() {
    let (w, h) = (32u32, 32u32);
    let px = gradient(w, h, true);
    let enc = Enc::new();
    let dec = Dec::new();
    // Bottom-up rows, data content, resized to 16x8, with packet lengths.
    let mut p = encode_params();
    p.flags = PNJ2K_ENCODE_FLIP_ROWS | PNJ2K_ENCODE_PACKET_LENGTHS | PNJ2K_ENCODE_FILL_TRANSPARENT;
    p.content = pnj2k_content::PNJ2K_CONTENT_DATA as u32;
    p.weighting = pnj2k_weighting::PNJ2K_WEIGHTING_DISTANCE as u32;
    p.pixels_per_degree = 30.0;
    p.resize_width = 16;
    p.resize_height = 8;
    p.rate = 0.5;
    p.quality_cap = 2.0;
    let mut buf = buffer();
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 4), &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    let cs = Cs::parse(&dec, &bytes);
    let mut i = info();
    // SAFETY: valid codestream and info.
    assert_eq!(unsafe { pnj2k_codestream_info(cs.0, &raw mut i) }, PNJ2K_OK);
    assert_eq!((i.width, i.height, i.components), (16, 8, 4));
    assert!(!i.colour_transform);
    assert!(bytes.windows(2).any(|m| m == [0xFF, 0x58]), "PLT");
}

#[test]
fn bad_encode_arguments_are_refused() {
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    let src = source(&px, 8, 8, 3);
    let mut buf = buffer();
    let call = |src: &pnj2k_source, p: *const pnj2k_encode_params, buf: &mut pnj2k_buffer| {
        // SAFETY: valid pointers or NULL.
        unsafe { pnj2k_encode(enc.0, src, p, buf) }
    };
    // SAFETY: NULL pointers are what is checked.
    unsafe {
        assert_eq!(
            pnj2k_encode(null_mut(), &raw const src, null(), &raw mut buf),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_encode(enc.0, null(), null(), &raw mut buf),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_encode(enc.0, &raw const src, null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
    };
    assert_ne!(enc.error(), "");
    let bad = |f: &dyn Fn(&mut pnj2k_encode_params)| {
        let mut p = encode_params();
        f(&mut p);
        p
    };
    for (what, p) in [
        ("struct_size", bad(&|p| p.struct_size = 3)),
        ("flags", bad(&|p| p.flags = 1 << 21)),
        ("content", bad(&|p| p.content = 9)),
        ("weighting", bad(&|p| p.weighting = 9)),
        ("distance", bad(&|p| p.weighting = 3)),
        ("resize", bad(&|p| p.resize_width = 4)),
        ("rate", bad(&|p| p.rate = -1.0)),
        ("cap", bad(&|p| p.quality_cap = f32::NAN)),
    ] {
        assert_eq!(
            call(&src, &raw const p, &mut buf),
            PNJ2K_INVALID_ARGUMENT,
            "{what}"
        );
    }
    // A size between the first ABI's and this one's, but ending halfway into
    // the codestream pointer, which would be read in part.
    let mut p = encode_params();
    p.struct_size = 60;
    assert_eq!(call(&src, &raw const p, &mut buf), PNJ2K_INVALID_ARGUMENT);
    assert!(enc.error().contains("alignment"), "{}", enc.error());
    // A buffer too short for the image, no pixels, a stride too short.
    let short = pnj2k_source { size: 10, ..src };
    assert_eq!(call(&short, null(), &mut buf), PNJ2K_INVALID_IMAGE);
    let null_pixels = pnj2k_source {
        pixels: null(),
        ..src
    };
    assert_eq!(call(&null_pixels, null(), &mut buf), PNJ2K_INVALID_ARGUMENT);
    let narrow = pnj2k_source { stride: 5, ..src };
    assert_eq!(call(&narrow, null(), &mut buf), PNJ2K_INVALID_IMAGE);
    assert!(buf.data.is_null());
}

/// Encode flags and decode flags share no bit, and each call refuses the
/// other's: a decode flag handed to an encode is not taken for an encode
/// flag of the same value.
#[test]
fn encode_and_decode_flags_are_apart() {
    let decode = PNJ2K_FLIP_ROWS
        | PNJ2K_FLOATING_POINT
        | PNJ2K_FLOAT_PLANES
        | PNJ2K_SRGB
        | PNJ2K_UPSAMPLE
        | PNJ2K_INTERPOLATE;
    let encode = PNJ2K_ENCODE_REVERSIBLE
        | PNJ2K_ENCODE_FLIP_ROWS
        | PNJ2K_ENCODE_PACKET_LENGTHS
        | PNJ2K_ENCODE_FILL_TRANSPARENT;
    assert_eq!(decode & encode, 0);
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    for flag in [
        PNJ2K_FLIP_ROWS,
        PNJ2K_FLOATING_POINT,
        PNJ2K_FLOAT_PLANES,
        PNJ2K_SRGB,
        PNJ2K_UPSAMPLE,
        PNJ2K_INTERPOLATE,
    ] {
        let p = pnj2k_encode_params {
            flags: flag,
            ..encode_params()
        };
        let mut buf = buffer();
        // SAFETY: valid encoder, source, params and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), &raw const p, &raw mut buf) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{flag:#x}");
    }
    let data = sample(1);
    let dec = Dec::new();
    let mut out = [0u8; 64];
    for flag in [
        PNJ2K_ENCODE_REVERSIBLE,
        PNJ2K_ENCODE_FLIP_ROWS,
        PNJ2K_ENCODE_PACKET_LENGTHS,
        PNJ2K_ENCODE_FILL_TRANSPARENT,
    ] {
        let mut p = params();
        p.flags = flag;
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s =
            unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{flag:#x}");
    }
}

/// `PNJ2K_INTERPOLATE` blends a subsampled component's samples where
/// `PNJ2K_UPSAMPLE` repeats them, and without it upsamples nothing.
#[test]
fn interpolate_blends_the_samples_upsample_repeats() {
    // Grey at every pixel of 4 by 4, and a second component at every
    // other one each way.
    let (grey, sparse) = ([0u8; 16], [0u8, 100, 0, 100]);
    let planes = [
        pnj2k::encode::PlaneRef::new(&grey[..], 4, 4, 4),
        pnj2k::encode::PlaneRef::new(&sparse[..], 2, 2, 2).subsampling(2, 2),
    ];
    let lossless = pnj2k::EncodeParams::builder()
        .reversible(true)
        .build()
        .unwrap();
    let data = pnj2k::Encoder::new(lossless)
        .encode(&pnj2k::encode::PlanarImage::new(4, 4, &planes))
        .unwrap();
    let dec = Dec::new();
    let decode = |flags: u32| {
        let mut out = [0u8; 32];
        let mut p = params();
        p.flags = flags;
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s =
            unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img) };
        // The first row's second channel.
        (s, (img.width, img.stride), [out[1], out[3], out[5], out[7]])
    };
    assert_eq!(decode(PNJ2K_UPSAMPLE), (PNJ2K_OK, (4, 8), [0, 0, 100, 100]));
    assert_eq!(
        decode(PNJ2K_UPSAMPLE | PNJ2K_INTERPOLATE),
        (PNJ2K_OK, (4, 8), [0, 50, 100, 100])
    );
    // Components of two sizes make no pixels until they are upsampled.
    assert_eq!(decode(PNJ2K_INTERPOLATE).0, PNJ2K_INVALID_REQUEST);
}

/// An encode checks `out` before it encodes: a NULL or malformed `out`,
/// or one still holding an earlier codestream, is refused before the
/// image is read and before the allocator is asked for anything.
#[test]
fn encode_checks_out_before_encoding() {
    let px = gradient(16, 16, false);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: a valid allocator that outlives the encoder.
    let enc = Enc(unsafe { pnj2k_encoder_new(&raw const a) });
    let src = source(&px, 16, 16, 3);
    // An image the encoder refuses, so that only a check of `out` first
    // gives PNJ2K_INVALID_ARGUMENT.
    let empty = pnj2k_source { width: 0, ..src };
    let mut bad = buffer();
    bad.struct_size = 1;
    // SAFETY: NULL and a malformed buffer are checked and refused.
    unsafe {
        let s = pnj2k_encode(enc.0, &raw const empty, null(), null_mut());
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", enc.error());
        let s = pnj2k_encode(enc.0, &raw const src, null(), &raw mut bad);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", enc.error());
    };
    assert_eq!(c.allocs.load(Ordering::Relaxed), 0);
    // A buffer an encode filled and nobody freed.
    let mut buf = buffer();
    // SAFETY: valid arguments; the buffer is freed once.
    unsafe {
        assert_eq!(
            pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf),
            PNJ2K_OK
        );
        let s = pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(enc.error().contains("pnj2k_buffer_free"), "{}", enc.error());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        pnj2k_buffer_free(&raw mut buf);
        assert_eq!(
            pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf),
            PNJ2K_OK
        );
        pnj2k_buffer_free(&raw mut buf);
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// `rate` is a fraction of the raw image above 0 and at most 1; anything
/// else is refused at the boundary before the encoder works out its layers.
#[test]
fn rate_is_refused_outside_0_to_1() {
    let px = [128u8; 4];
    let enc = Enc::new();
    let src = source(&px, 2, 2, 1);
    for rate in [
        f32::MAX,
        f32::INFINITY,
        f32::NAN,
        2.0,
        1.0001,
        -1.0,
        -f32::MIN_POSITIVE,
    ] {
        let p = pnj2k_encode_params {
            rate,
            ..encode_params()
        };
        let mut buf = buffer();
        // SAFETY: valid encoder, source, params and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &raw const src, &raw const p, &raw mut buf) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{rate}: {}", enc.error());
        assert!(enc.error().contains("rate"), "{}", enc.error());
    }
    for rate in [1.0, 0.5, 1e-6] {
        let p = pnj2k_encode_params {
            rate,
            ..encode_params()
        };
        let mut buf = buffer();
        // SAFETY: valid encoder, source, params and buffer; freed once.
        unsafe {
            let s = pnj2k_encode(enc.0, &raw const src, &raw const p, &raw mut buf);
            assert_eq!(s, PNJ2K_OK, "{rate}: {}", enc.error());
            pnj2k_buffer_free(&raw mut buf);
        }
    }
}

/// Strides whose rows run past the end of memory: `stride * (height - 1)`
/// overflows, or passes `isize::MAX`.
const HUGE_STRIDES: [usize; 3] = [1 << 63, 1 << 62, usize::MAX];

/// A resize's output stride is checked with checked arithmetic: a stride
/// whose rows overflow is refused before anything is written.
#[test]
fn resize_refuses_an_output_stride_that_overflows() {
    let px = [10u8, 20, 30];
    let enc = Enc::new();
    for stride in HUGE_STRIDES {
        let mut dst = [7u8; 1];
        let mut img = image(&mut dst);
        img.stride = stride;
        // SAFETY: the stride is checked and refused before any write.
        let s = unsafe { pnj2k_resize(enc.0, &source(&px, 1, 3, 1), 1, 3, 0, &raw mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{stride}: {}", enc.error());
        assert!(enc.error().contains("stride"), "{}", enc.error());
        assert_eq!(dst, [7]);
    }
}

/// A source stride whose rows overflow is refused at the boundary, by an
/// encode and a resize alike, rather than reaching the core.
#[test]
fn a_source_stride_that_overflows_is_refused() {
    let px = [0u8; 16];
    let enc = Enc::new();
    let mut out = [0u8; 4];
    for stride in HUGE_STRIDES {
        let src = pnj2k_source {
            stride,
            ..source(&px, 1, 3, 1)
        };
        let mut buf = buffer();
        // SAFETY: valid encoder, source and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf) };
        assert_eq!(
            s,
            PNJ2K_INVALID_ARGUMENT,
            "encode {stride}: {}",
            enc.error()
        );
        assert!(buf.data.is_null());
        let mut img = image(&mut out);
        // SAFETY: valid encoder, source and image.
        let s = unsafe { pnj2k_resize(enc.0, &raw const src, 1, 1, 0, &raw mut img) };
        assert_eq!(
            s,
            PNJ2K_INVALID_ARGUMENT,
            "resize {stride}: {}",
            enc.error()
        );
    }
    // A source buffer shorter than its rows is an invalid request.
    let src = pnj2k_source {
        stride: 8,
        ..source(&px, 1, 3, 1)
    };
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_IMAGE, "{}", enc.error());
}

/// A decode's output stride whose rows overflow is refused as an argument
/// no buffer can meet, by a decode and an image info alike.
#[test]
fn a_decode_stride_that_overflows_is_refused() {
    let data = sample(1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    for stride in HUGE_STRIDES {
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        img.stride = stride;
        // SAFETY: the stride is checked and refused before any write.
        let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{stride}: {}", dec.error());
        let mut img = owned_image();
        img.stride = stride;
        // SAFETY: valid decoder, codestream and image.
        let s = unsafe { pnj2k_codestream_image_info(dec.0, cs.0, null(), &raw mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{stride}: {}", dec.error());
    }
}

/// An encode and a resize take 1 to 16 channels, and refuse any other
/// count alike.
#[test]
fn channel_counts_outside_1_to_16_are_invalid_images() {
    let px = vec![0u8; 8 * 8 * 300];
    let enc = Enc::new();
    let mut out = vec![0u8; 4 * 4 * 300];
    for channels in [0, 17, 255, 256, 300] {
        let src = source(&px, 8, 8, channels);
        let mut buf = buffer();
        // SAFETY: valid encoder, source and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf) };
        assert_eq!(s, PNJ2K_INVALID_IMAGE, "encode, {channels} channels");
        assert!(enc.error().contains("1 to 16"), "{}", enc.error());
        let mut img = image(&mut out);
        // SAFETY: valid encoder, source and image.
        let s = unsafe { pnj2k_resize(enc.0, &raw const src, 4, 4, 0, &raw mut img) };
        assert_eq!(s, PNJ2K_INVALID_IMAGE, "resize, {channels} channels");
        assert!(enc.error().contains("1 to 16"), "{}", enc.error());
    }
    let src = source(&px, 8, 8, 16);
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer; the buffer is freed once.
    unsafe {
        assert_eq!(
            pnj2k_encode(enc.0, &raw const src, null(), &raw mut buf),
            PNJ2K_OK
        );
        pnj2k_buffer_free(&raw mut buf);
    }
}

/// A failure's message says what was wrong and does not say its status
/// again: a program prints it after `pnj2k_status_message`'s description
/// of the status. So a request the C API or the codec refuses has no
/// "invalid request: " before it, an unsupported codestream no
/// "unsupported: " and strict mode's refusal no "strict mode: ", where
/// `pnj2k::Error`'s text has them; and one whose text is the status's
/// description and no more gives it whole, a message never being empty.
#[test]
fn a_failures_message_does_not_repeat_its_status() {
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    let mut buf = buffer();
    let mut out = [0u8; 4 * 4 * 3];
    let none = pnj2k_source {
        width: 0,
        ..source(&px, 8, 8, 3)
    };
    // SAFETY: valid encoder, source and buffer; the codec refuses the
    // encode before it writes.
    let s = unsafe { pnj2k_encode(enc.0, &raw const none, null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_IMAGE);
    assert_eq!(enc.error(), "an image of no samples");

    let data = sample(3);
    let dec = Dec::new();
    let mut cs = null_mut();
    let mut p = params();
    (p.region_x, p.region_y, p.region_width, p.region_height) = (100, 100, 4, 4);
    let mut pixels = [0u8; 256];
    // SAFETY: valid decoder, data, params and image; the codec refuses
    // the region before anything is written.
    let s = unsafe {
        pnj2k_decode(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &mut image(&mut pixels),
        )
    };
    assert_eq!(s, PNJ2K_INVALID_REQUEST);
    assert_eq!(dec.error(), "the region lies outside the image");

    // A code-block style with bit 7 set, Part 15's mixed code-blocks: the
    // style byte follows the COD marker, Lcod, Scod, SGcod and three bytes
    // of SPcod.
    let mut mixed = data.clone();
    let cod = mixed
        .windows(2)
        .position(|m| m == [0xFF, 0x52])
        .expect("a COD marker segment");
    mixed[cod + 12] |= 0x80;
    // SAFETY: valid decoder, data and out pointer.
    let s =
        unsafe { pnj2k_codestream_parse(dec.0, mixed.as_ptr(), mixed.len(), null(), &raw mut cs) };
    assert_eq!(s, PNJ2K_UNSUPPORTED);
    assert_eq!(dec.error(), "code-block style bit 7 (Part 15)");

    let cut = &data[..data.len() - 2];
    let mut strict = parse_params();
    strict.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
    // SAFETY: valid decoder, data, params and out pointer.
    let s = unsafe {
        pnj2k_codestream_parse(
            dec.0,
            cut.as_ptr(),
            cut.len(),
            &raw const strict,
            &raw mut cs,
        )
    };
    assert_eq!(s, PNJ2K_STRICT);
    let Err(pnj2k::Error::Strict(warning)) = pnj2k::Codestream::parse(cut, pnj2k::Mode::Strict)
    else {
        panic!("strict mode takes the cut codestream");
    };
    assert_eq!(dec.error(), warning.to_string());

    // SAFETY: valid decoder, data and out pointer.
    let s = unsafe { pnj2k_codestream_parse(dec.0, b"GIF89a".as_ptr(), 6, null(), &raw mut cs) };
    assert_eq!(s, PNJ2K_NOT_JPEG2000);
    assert_eq!(dec.error(), "not a JPEG 2000 codestream or JP2 file");
    assert!(cs.is_null());

    let short = pnj2k_source {
        size: 10,
        ..source(&px, 8, 8, 3)
    };
    let deep = pnj2k_source {
        bits: 12,
        ..source(&px, 8, 8, 3)
    };
    // SAFETY: valid encoder, source and buffer; the encode is refused
    // before it writes.
    let s = unsafe { pnj2k_encode(enc.0, &raw const short, null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_IMAGE);
    assert_eq!(
        enc.error(),
        "a source buffer of 10 bytes for an image of 192"
    );
    // SAFETY: valid encoder, source and image; the resize is refused
    // before it writes.
    let s = unsafe { pnj2k_resize(enc.0, &raw const deep, 4, 4, 0, &mut image(&mut out)) };
    assert_eq!(s, PNJ2K_INVALID_REQUEST);
    assert_eq!(enc.error(), "a resize of 12-bit samples: 8-bit rows only");
}

/// The last error of a NULL decoder or encoder is a static message saying
/// so, the message a call given it would have kept.
#[test]
fn last_error_of_null_says_it_is_null() {
    // SAFETY: NULL gives a static string.
    let (d, e) = unsafe {
        (
            CStr::from_ptr(pnj2k_decoder_last_error(null())),
            CStr::from_ptr(pnj2k_encoder_last_error(null())),
        )
    };
    assert_eq!(d.to_str().unwrap(), "the decoder is NULL");
    assert_eq!(e.to_str().unwrap(), "the encoder is NULL");
}

#[test]
fn encodes_take_memory_from_the_allocator_and_give_it_back() {
    let px = gradient(16, 16, false);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: a valid allocator that outlives the encoder.
    let enc = Enc(unsafe { pnj2k_encoder_new(&raw const a) });
    let mut buf = buffer();
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(c.frees.load(Ordering::Relaxed), 1);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
    let refusing = Counting {
        refuse: true,
        ..Counting::default()
    };
    let a = allocator(&refusing);
    // SAFETY: as above.
    let enc = Enc(unsafe { pnj2k_encoder_new(&raw const a) });
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
    assert!(enc.error().contains("NULL"));
    // A malformed allocator makes no encoder.
    let half = pnj2k_allocator {
        deallocate: None,
        ..allocator(&c)
    };
    // SAFETY: the allocator is checked and refused.
    assert!(unsafe { pnj2k_encoder_new(&raw const half) }.is_null());
}

/// Each entry point of the encoder's side, with a panic raised inside its
/// guard: it returns `PNJ2K_INTERNAL` and keeps the message, and the
/// encoder works afterwards. A constructor returns NULL, and a free frees
/// nothing.
#[test]
fn encoder_panics_are_caught_at_the_boundary() {
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    let mut buf = buffer();
    let plane = [0u8; 64];
    let one = pnj2k_component_source {
        struct_size: size_of::<pnj2k_component_source>(),
        samples: plane.as_ptr().cast(),
        size: plane.len(),
        stride: 0,
        sample_type: pnj2k_sample_type::PNJ2K_SAMPLES_U8 as u32,
        width: 8,
        height: 8,
        precision: 8,
        is_signed: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    };
    let planar = pnj2k_components {
        struct_size: size_of::<pnj2k_components>(),
        width: 8,
        height: 8,
        x0: 0,
        y0: 0,
        components: &raw const one,
        count: 1,
    };
    let mut out = [0u8; 4 * 4 * 3];
    panics!(
        "encode_components",
        pnj2k_encode_components(enc.0, &raw const planar, null(), &raw mut buf)
    );
    panics!(
        "resize",
        pnj2k_resize(enc.0, &source(&px, 8, 8, 3), 4, 4, 0, &mut image(&mut out))
    );
    hook::arm();
    // SAFETY: valid arguments; the hook panics inside the guard.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_INTERNAL);
    assert!(enc.error().contains("the test hook"));
    // The encoder works again.
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_OK);
    let kept = buf;
    hook::arm();
    // SAFETY: the hook's panic is caught; the buffer is left alone.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(buf.data, kept.data);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    hook::arm();
    // SAFETY: the hook panics inside the guard; no encoder is made.
    assert!(unsafe { pnj2k_encoder_new(null()) }.is_null());
    // SAFETY: an encoder made here and freed once, by the second free: the
    // hook stops the first before it frees.
    unsafe {
        let other = pnj2k_encoder_new(null());
        hook::arm();
        pnj2k_encoder_free(other);
        let s = pnj2k_encode(other, &source(&px, 8, 8, 3), null(), &raw mut buf);
        assert_eq!(s, PNJ2K_OK);
        pnj2k_buffer_free(&raw mut buf);
        pnj2k_encoder_free(other);
    };
}

#[test]
fn resizes_into_the_callers_buffer() {
    // Black and white columns shrink to the grey of half the light.
    let px: Vec<u8> = (0..4 * 2)
        .flat_map(|i| if i % 2 == 0 { [0u8; 3] } else { [255u8; 3] })
        .collect();
    let enc = Enc::new();
    let mut out = [0u8; 2 * 3 + 2];
    let mut img = image(&mut out);
    img.stride = 8;
    // SAFETY: valid encoder, source and image.
    let s = unsafe { pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    assert_eq!((img.width, img.height, img.stride), (2, 1, 8));
    assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGB8 as u32);
    assert!(
        out[..6].iter().all(|&v| (186..=190).contains(&v)),
        "{out:?}"
    );
    // Data averages as it is.
    let mut img = image(&mut out);
    // SAFETY: as above.
    let s = unsafe { pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 1, &raw mut img) };
    assert_eq!(s, PNJ2K_OK);
    assert!(out[..6].iter().all(|&v| v == 128 || v == 127), "{out:?}");
    // A buffer too small, a stride too short, NULL pixels, an unknown
    // content, a size of nothing.
    let mut small = [0u8; 4];
    let mut img = image(&mut small);
    // SAFETY: the sizes are checked and refused.
    unsafe {
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img),
            PNJ2K_BUFFER_TOO_SMALL
        );
        let mut img = image(&mut out);
        img.stride = 3;
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img),
            PNJ2K_BUFFER_TOO_SMALL
        );
        let mut img = owned_image();
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 7, &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 0, 1, 0, &raw mut img),
            PNJ2K_INVALID_REQUEST
        );
        assert_eq!(
            pnj2k_resize(null_mut(), &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        hook::arm();
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &raw mut img),
            PNJ2K_INTERNAL
        );
    }
}

/// Codestream parameters with nothing set.
fn codestream_params() -> pnj2k_codestream_params {
    // SAFETY: integers, a float and raw pointers, for which zeros are
    // values.
    let mut c: pnj2k_codestream_params = unsafe { std::mem::zeroed() };
    c.struct_size = size_of::<pnj2k_codestream_params>();
    c
}

/// JP2 parameters with nothing set.
fn jp2_params() -> pnj2k_jp2_params {
    // SAFETY: integers and raw pointers, for which zeros are values.
    let mut j: pnj2k_jp2_params = unsafe { std::mem::zeroed() };
    j.struct_size = size_of::<pnj2k_jp2_params>();
    j
}

/// Encodes `src` with `p` through `encode`, failing the test where it
/// fails, and gives the bytes.
fn encoded(src: &pnj2k_source, p: &pnj2k_encode_params) -> Result<Vec<u8>, (pnj2k_status, String)> {
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, source, params and buffer.
    let s = unsafe { pnj2k_encode(enc.0, src, p, &raw mut buf) };
    if s != PNJ2K_OK {
        return Err((s, enc.error()));
    }
    let bytes = contents(&buf);
    // SAFETY: the buffer the encode filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    Ok(bytes)
}

/// A zeroed struct, and NULL, take Part 1's defaults; the Second Life
/// preset takes its schedule.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn a_zeroed_struct_takes_part_1s_defaults() {
    let (w, h) = (96u32, 80u32);
    let px = gradient(w, h, true);
    let src = source(&px, w, h, 4);
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    for params in [&raw const p, null()] {
        let enc = Enc::new();
        let mut buf = buffer();
        // SAFETY: valid encoder, source, params or NULL, and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &raw const src, params, &raw mut buf) };
        assert_eq!(s, PNJ2K_OK, "{}", enc.error());
        let bytes = contents(&buf);
        // SAFETY: the buffer the encode filled, freed once.
        unsafe { pnj2k_buffer_free(&raw mut buf) };
        let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
        let info = cs.info();
        // One layer, five levels, the 9/7, and the alpha channel kept,
        // though it is opaque in half the image only.
        assert_eq!((info.layers, cs.max_reduce()), (1, 5));
        assert_eq!(cs.components().len(), 4);
    }
    p.preset = pnj2k_preset::PNJ2K_PRESET_SECOND_LIFE as u32;
    let bytes = encoded(&src, &p).unwrap();
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    assert!(cs.info().layers > 1);
    p.preset = 2;
    assert_eq!(encoded(&src, &p).unwrap_err().0, PNJ2K_INVALID_ARGUMENT);
}

/// Each member of the codestream parameters that `fields` names reaches
/// the encode, and the rest stay the preset's.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn codestream_params_reach_the_encoder() {
    let (w, h) = (100u32, 70u32);
    let px = gradient(w, h, false);
    let src = source(&px, w, h, 3);
    let layers = [
        pnj2k_layer {
            struct_size: size_of::<pnj2k_layer>(),
            kind: pnj2k_layer_kind::PNJ2K_LAYER_BYTES as u32,
            reserved: 0,
            value: 2500.0,
        },
        pnj2k_layer {
            struct_size: size_of::<pnj2k_layer>(),
            kind: pnj2k_layer_kind::PNJ2K_LAYER_ALL as u32,
            reserved: 0,
            value: 0.0,
        },
    ];
    let precincts = [7u8, 7, 6, 6];
    let comp_precincts = [5u8, 5];
    let components = [pnj2k_component_params {
        struct_size: size_of::<pnj2k_component_params>(),
        fields: PNJ2K_COMP_LEVELS | PNJ2K_COMP_CODE_BLOCKS | PNJ2K_COMP_PRECINCTS,
        component: 2,
        levels: 2,
        reversible: 0,
        block_width: 16,
        block_height: 16,
        block_style: 0,
        quantisation_style: 0,
        guard_bits: 0,
        step: 0.0,
        precincts: comp_precincts.as_ptr(),
        precinct_count: 1,
    }];
    let rects = [10u32, 10, 20, 20];
    let roi = pnj2k_roi {
        struct_size: size_of::<pnj2k_roi>(),
        rects: rects.as_ptr(),
        rect_count: 1,
        mask: null(),
        mask_width: 0,
        mask_height: 0,
        components: null(),
        component_count: 0,
    };
    let text = b"text";
    let comments = [pnj2k_comment {
        struct_size: size_of::<pnj2k_comment>(),
        data: text.as_ptr(),
        len: text.len(),
        registration: 1,
        reserved: 0,
    }];
    let registration = [0u16, 0, 100, 200, 300, 400];
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_TILES
        | PNJ2K_CS_TILE_PARTS
        | PNJ2K_CS_LEVELS
        | PNJ2K_CS_COLOUR_TRANSFORM
        | PNJ2K_CS_CODE_BLOCKS
        | PNJ2K_CS_BLOCK_STYLE
        | PNJ2K_CS_PRECINCTS
        | PNJ2K_CS_PROGRESSION
        | PNJ2K_CS_LAYERS
        | PNJ2K_CS_MARKERS
        | PNJ2K_CS_COMPONENTS
        | PNJ2K_CS_ROI
        | PNJ2K_CS_COMMENTS
        | PNJ2K_CS_REGISTRATION;
    (c.tile_width, c.tile_height, c.tile_x0, c.tile_y0) = (64, 48, 0, 0);
    c.tile_parts = pnj2k_tile_parts::PNJ2K_TILE_PARTS_LAYERS as u32;
    c.levels = 3;
    c.colour_transform = 0;
    (c.block_width, c.block_height) = (32, 32);
    c.block_style = PNJ2K_BLOCK_TERMINATE_ALL | PNJ2K_BLOCK_SEGMENTATION;
    (c.precincts, c.precinct_count) = (precincts.as_ptr(), 2);
    c.progression = pnj2k_progression::PNJ2K_PROGRESSION_RPCL as u32;
    (c.layers, c.layer_count) = (layers.as_ptr(), 2);
    c.markers = PNJ2K_MARKER_SOP | PNJ2K_MARKER_EPH | PNJ2K_MARKER_TLM;
    (c.components, c.component_count) = (components.as_ptr(), 1);
    c.roi = &raw const roi;
    (c.comments, c.comment_count) = (comments.as_ptr(), 1);
    (c.registration, c.registration_count) = (registration.as_ptr(), 3);
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE | PNJ2K_ENCODE_PACKET_LENGTHS;
    p.codestream = &raw const c;
    let bytes = encoded(&src, &p).unwrap();
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    let info = cs.info();
    assert_eq!((info.tile_width, info.tile_height, info.tiles), (64, 48, 4));
    assert_eq!(info.layers, 2);
    assert_eq!(info.progression, pnj2k::Progression::Rpcl);
    assert_eq!((info.code_block_width, info.code_block_height), (32, 32));
    assert!(!info.colour_transform);
    assert_eq!(cs.max_reduce(), 2);
    assert_eq!(cs.comments()[0].data, text);
    // SOP before each packet, and TLM, RGN, CRG and PLT among the
    // headers.
    let has = |code: [u8; 2]| bytes.windows(2).any(|w| w == code);
    for code in [
        [0xFF, 0x91],
        [0xFF, 0x55],
        [0xFF, 0x5E],
        [0xFF, 0x63],
        [0xFF, 0x58],
    ] {
        assert!(has(code), "{code:02X?}");
    }
    // Every pass back.
    let planes = pnj2k::Decoder::new()
        .decode_planes(&cs, &bytes, &pnj2k::DecodeRequest::new())
        .unwrap();
    for (k, p) in planes.planes().iter().enumerate() {
        for i in 0..(w * h) as usize {
            let v = p.get(i as u32 % w, i as u32 / w);
            assert_eq!(v, i64::from(px[3 * i + k]), "component {k} sample {i}");
        }
    }
}

/// How HT code-blocks are written over several layers reaches the
/// encoder: with several sets the codestream is the one the library gives
/// for them, and with one set, or with the member not named, the one it
/// gives for one. A struct of the size it had before the member is read
/// without it; a value that names neither way, and a reserved field that
/// is set, are refused.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn ht_sets_reach_the_encoder() {
    let (w, h) = (96u32, 80u32);
    let px = gradient(w, h, false);
    let src = source(&px, w, h, 3);
    let sizes = [1500u64, 4000, 9000];
    let layers = sizes.map(|size| pnj2k_layer {
        struct_size: size_of::<pnj2k_layer>(),
        kind: pnj2k_layer_kind::PNJ2K_LAYER_BYTES as u32,
        reserved: 0,
        value: size as f64,
    });
    let params = |fields: u64, sets: u32| {
        let mut c = codestream_params();
        c.fields = PNJ2K_CS_BLOCK_STYLE | PNJ2K_CS_LAYERS | fields;
        c.block_style = PNJ2K_BLOCK_HT;
        (c.layers, c.layer_count) = (layers.as_ptr(), layers.len());
        c.ht_sets = sets;
        c
    };
    let encode = |c: &pnj2k_codestream_params| {
        let mut p = encode_params();
        p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
        p.codestream = c;
        encoded(&src, &p)
    };
    let (one, several) = (
        pnj2k_ht_sets::PNJ2K_HT_SETS_SINGLE as u32,
        pnj2k_ht_sets::PNJ2K_HT_SETS_MULTIPLE as u32,
    );
    let single = encode(&params(PNJ2K_CS_HT_SETS, one)).unwrap();
    let multiple = encode(&params(PNJ2K_CS_HT_SETS, several)).unwrap();
    assert_ne!(single, multiple);
    // Not named, the member counts for nothing.
    assert_eq!(encode(&params(0, several)).unwrap(), single);
    // The library's own, of the same parameters.
    let image = pnj2k::ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for (sets, bytes) in [
        (pnj2k::encode::HtSets::Single, &single),
        (pnj2k::encode::HtSets::Multiple, &multiple),
    ] {
        let params = pnj2k::EncodeParams::builder()
            .block_style(pnj2k::encode::BlockStyle::HT)
            .ht_sets(sets)
            .layers(&sizes.map(pnj2k::encode::Layer::Bytes))
            .build()
            .unwrap();
        let own = pnj2k::Encoder::new(params).encode(&image).unwrap();
        assert_eq!(&own, bytes, "{sets:?}");
    }
    // A program built before the member passes the size the struct had,
    // and what lies past it is not read.
    let mut before = params(PNJ2K_CS_HT_SETS, several);
    before.struct_size = 192;
    assert_eq!(encode(&before).unwrap(), single);
    let refused = |c: &pnj2k_codestream_params, want: &str| {
        let (s, m) = encode(c).unwrap_err();
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{want}: {m}");
        assert!(m.contains(want), "{want}: {m}");
    };
    refused(&params(PNJ2K_CS_HT_SETS, 2), "pnj2k_ht_sets");
}

/// Fields, enumerations and values past their ranges are refused, each
/// with a message naming it.
#[test]
fn codestream_and_jp2_params_out_of_range_are_refused() {
    let px = gradient(16, 16, false);
    let src = source(&px, 16, 16, 3);
    let refused = |c: &pnj2k_codestream_params, want: &str| {
        let mut p = encode_params();
        p.codestream = c;
        let (s, m) = encoded(&src, &p).unwrap_err();
        assert!(
            matches!(s, PNJ2K_INVALID_ARGUMENT | PNJ2K_INVALID_REQUEST),
            "{want}: {s} {m}"
        );
        assert!(m.contains(want), "{want}: {m}");
    };
    let mut c = codestream_params();
    c.fields = 1 << 40;
    refused(&c, "unknown bits");
    c.fields = PNJ2K_CS_PROGRESSION;
    c.progression = 5;
    refused(&c, "pnj2k_progression");
    c.fields = PNJ2K_CS_LEVELS;
    c.levels = 300;
    refused(&c, "levels");
    c.fields = PNJ2K_CS_BLOCK_STYLE;
    c.block_style = 0x80;
    refused(&c, "block_style");
    // HT code-blocks take no flag of Part 1's coder.
    c.block_style = PNJ2K_BLOCK_HT | PNJ2K_BLOCK_BYPASS;
    refused(&c, "HT code-blocks");
    c.fields = PNJ2K_CS_MARKERS;
    c.markers = 0x80;
    refused(&c, "markers");
    let half = [pnj2k_layer {
        struct_size: size_of::<pnj2k_layer>(),
        kind: pnj2k_layer_kind::PNJ2K_LAYER_BYTES as u32,
        reserved: 0,
        value: 100.5,
    }];
    c.fields = PNJ2K_CS_LAYERS;
    (c.layers, c.layer_count) = (half.as_ptr(), 1);
    refused(&c, "whole number");
    c.layer_count = 0;
    refused(&c, "layer");
    c.fields = PNJ2K_CS_PRECINCTS;
    (c.precincts, c.precinct_count) = (null(), 2);
    refused(&c, "precincts is NULL");
    // A JP2 header with both kinds of colour, and a mapping without a
    // palette.
    let icc = [0u8; 4];
    let mut j = jp2_params();
    (j.enumerated, j.icc, j.icc_len) = (16, icc.as_ptr(), 4);
    let mut p = encode_params();
    p.jp2 = &raw const j;
    assert!(encoded(&src, &p).unwrap_err().1.contains("both"));
    let mapping = [pnj2k_channel_mapping {
        struct_size: size_of::<pnj2k_channel_mapping>(),
        component: 0,
        palette_column: 0,
    }];
    let mut j = jp2_params();
    (j.mapping, j.mapping_count) = (mapping.as_ptr(), 1);
    p.jp2 = &raw const j;
    assert!(
        encoded(&src, &p)
            .unwrap_err()
            .1
            .contains("without a palette")
    );
    // What the encoder checks itself: an enumerated space JP2 lacks.
    let mut j = jp2_params();
    j.enumerated = 12;
    p.jp2 = &raw const j;
    let (s, m) = encoded(&src, &p).unwrap_err();
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{m}");
}

/// Each `PNJ2K_MARKER_*` flag is the library's marker flag of its name,
/// the same bit: `params::codestream` takes the bits as they are.
#[test]
fn marker_flags_are_the_librarys() {
    use pnj2k::encode::Markers as M;
    let flags = [
        (PNJ2K_MARKER_SOP, M::SOP),
        (PNJ2K_MARKER_EPH, M::EPH),
        (PNJ2K_MARKER_TLM, M::TLM),
        (PNJ2K_MARKER_PLT, M::PLT),
        (PNJ2K_MARKER_PLM, M::PLM),
        (PNJ2K_MARKER_PPM, M::PPM),
        (PNJ2K_MARKER_PPT, M::PPT),
    ];
    let mut all = 0;
    for (flag, marker) in flags {
        assert_eq!(flag, u32::from(marker.bits()), "{marker:?}");
        all |= flag;
    }
    // The library has no other.
    let named = (0..8).filter(|&i| M::from_bits(1 << i).is_some()).count();
    assert_eq!(named as u32, all.count_ones());
}

/// Each `PNJ2K_BLOCK_*` flag is the library's code-block style flag of
/// its name, bit for bit, as T.800 Table A.19 and T.814 number them: an
/// encode hands `block_style` to `BlockStyle::from_bits` as it is.
#[test]
fn block_style_flags_are_the_librarys() {
    use pnj2k::encode::BlockStyle as B;
    for (c, flag) in [
        (PNJ2K_BLOCK_BYPASS, B::BYPASS),
        (PNJ2K_BLOCK_RESET, B::RESET),
        (PNJ2K_BLOCK_TERMINATE_ALL, B::TERMINATE_ALL),
        (PNJ2K_BLOCK_VERTICALLY_CAUSAL, B::VERTICALLY_CAUSAL),
        (PNJ2K_BLOCK_PREDICTABLE, B::PREDICTABLE),
        (PNJ2K_BLOCK_SEGMENTATION, B::SEGMENTATION),
        (PNJ2K_BLOCK_HT, B::HT),
    ] {
        assert_eq!(c, u32::from(flag.bits()), "{flag:?}");
    }
}

/// A NULL pointer whose count, size or field bit says it holds something
/// is refused, as everywhere else, rather than read as none: an encode
/// would lose the palette, mask, components, region or profile asked for.
#[test]
fn a_null_pointer_with_a_count_is_refused() {
    let px = gradient(16, 16, false);
    let src = source(&px, 16, 16, 3);
    let refused = |c: Option<&pnj2k_codestream_params>, j: Option<&pnj2k_jp2_params>, want| {
        let mut p = encode_params();
        p.codestream = c.map_or(null(), ptr::from_ref);
        p.jp2 = j.map_or(null(), ptr::from_ref);
        let (s, m) = encoded(&src, &p).unwrap_err();
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{want}: {m}");
        assert!(m.contains(want), "{want}: {m}");
    };
    // A region of interest named and not given.
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_ROI;
    refused(Some(&c), None, "pnj2k_roi pointer is NULL");
    // A mask of a size, and components of a count, with no values.
    let rect = [0u32, 0, 8, 8];
    let roi = |f: fn(&mut pnj2k_roi)| {
        let mut r = pnj2k_roi {
            struct_size: size_of::<pnj2k_roi>(),
            rects: rect.as_ptr(),
            rect_count: 1,
            mask: null(),
            mask_width: 0,
            mask_height: 0,
            components: null(),
            component_count: 0,
        };
        f(&mut r);
        r
    };
    let masked = roi(|r| (r.mask_width, r.mask_height) = (16, 16));
    c.roi = &raw const masked;
    refused(Some(&c), None, "mask is NULL");
    let some = roi(|r| r.component_count = 1);
    c.roi = &raw const some;
    refused(Some(&c), None, "components is NULL");
    // The same region with neither encodes.
    let plain = roi(|_| {});
    c.roi = &raw const plain;
    let mut p = encode_params();
    p.codestream = &raw const c;
    encoded(&src, &p).unwrap();
    // A palette's columns or values, and an ICC profile's bytes, counted
    // and not given.
    let mut j = jp2_params();
    j.palette_column_count = 1;
    refused(None, Some(&j), "palette_columns is NULL");
    let mut j = jp2_params();
    j.palette_value_count = 3;
    refused(None, Some(&j), "palette_values without palette_columns");
    let mut j = jp2_params();
    j.icc_len = 4;
    refused(None, Some(&j), "icc is NULL");
}

/// A JP2 header's palette, mapping, channel definitions and resolutions
/// read back as given.
#[test]
fn jp2_params_write_a_jp2_file() {
    let (w, h) = (12u32, 10u32);
    let idx: Vec<u8> = (0..w * h).map(|i| (i % 4) as u8).collect();
    let src = source(&idx, w, h, 1);
    let columns = [7u8, 7, 7];
    let values = [0i64, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
    let mapping: Vec<pnj2k_channel_mapping> = (0..3)
        .map(|c| pnj2k_channel_mapping {
            struct_size: size_of::<pnj2k_channel_mapping>(),
            component: 0,
            palette_column: c,
        })
        .collect();
    // Green and red swapped: colours in order would write no box (T.800
    // I.5.3.6).
    let channels: Vec<pnj2k_channel_definition> = [2, 1, 3]
        .into_iter()
        .zip(0..)
        .map(|(association, c)| pnj2k_channel_definition {
            struct_size: size_of::<pnj2k_channel_definition>(),
            channel: c,
            kind: 0,
            association,
            reserved: 0,
        })
        .collect();
    let display = pnj2k_resolution {
        struct_size: size_of::<pnj2k_resolution>(),
        vertical_numerator: 72,
        vertical_denominator: 1,
        vertical_exponent: -2,
        horizontal_numerator: 96,
        horizontal_denominator: 2,
        horizontal_exponent: 1,
    };
    let mut j = jp2_params();
    j.flags = PNJ2K_JP2_COLOURSPACE_UNKNOWN;
    (j.palette_columns, j.palette_column_count) = (columns.as_ptr(), 3);
    (j.palette_values, j.palette_value_count) = (values.as_ptr(), values.len());
    (j.mapping, j.mapping_count) = (mapping.as_ptr(), 3);
    (j.channels, j.channel_count) = (channels.as_ptr(), 3);
    j.display_resolution = &raw const display;
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    p.jp2 = &raw const j;
    let bytes = encoded(&src, &p).unwrap();
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    let hdr = cs.jp2_header().unwrap();
    assert!(hdr.colourspace_unknown);
    assert_eq!(hdr.colour, [pnj2k::jp2::Colour::SRGB]);
    let palette = hdr.palette.as_ref().unwrap();
    assert_eq!(
        (palette.entries, palette.values.as_slice()),
        (4, &values[..])
    );
    assert_eq!(hdr.mapping.len(), 3);
    assert_eq!(
        hdr.channels
            .iter()
            .map(|c| (c.channel, c.kind, c.association))
            .collect::<Vec<_>>(),
        [(0, 0, 2), (1, 0, 1), (2, 0, 3)]
    );
    assert_eq!(
        hdr.display_resolution,
        Some(pnj2k::jp2::Resolution::new((72, 1, -2), (96, 2, 1)))
    );
    assert_eq!(hdr.capture_resolution, None);
}

/// Rows of 9 to 16 bits in `uint16_t` encode as components of that
/// precision, and decode back.
#[test]
fn deep_rows_encode_as_components_of_their_bits() {
    let (w, h) = (20u32, 14u32);
    let samples: Vec<u16> = (0..w * h * 2).map(|i| (i * 37 % 4096) as u16).collect();
    let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let mut src = source(&bytes, w, h, 2);
    src.bits = 12;
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    let out = encoded(&src, &p).unwrap();
    let cs = pnj2k::Codestream::parse(&out, pnj2k::Mode::Strict).unwrap();
    assert!(cs.components().iter().all(|c| c.precision == 12));
    let planes = pnj2k::Decoder::new()
        .decode_planes(&cs, &out, &pnj2k::DecodeRequest::new())
        .unwrap();
    for (i, &v) in samples.iter().enumerate() {
        let (k, at) = (i % 2, (i / 2) as u32);
        assert_eq!(
            planes.planes()[k].get(at % w, at / w),
            i64::from(v),
            "sample {i}"
        );
    }
    // A sample past its bits, bits past 16, and a resize of deep rows.
    let mut over = samples.clone();
    over[5] = 4096;
    let over: Vec<u8> = over.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let mut src = source(&over, w, h, 2);
    src.bits = 12;
    assert_eq!(encoded(&src, &p).unwrap_err().0, PNJ2K_INVALID_IMAGE);
    src.bits = 17;
    assert_eq!(encoded(&src, &p).unwrap_err().0, PNJ2K_INVALID_ARGUMENT);
    src.bits = 12;
    let enc = Enc::new();
    let mut px = vec![0u8; 400];
    let mut img = image(&mut px);
    // SAFETY: valid encoder, source and image.
    let s = unsafe { pnj2k_resize(enc.0, &raw const src, 4, 4, 0, &raw mut img) };
    assert_eq!(s, PNJ2K_INVALID_REQUEST);
}

/// Rows of `uint16_t` at an odd address, or an odd number of bytes apart,
/// encode as the same rows aligned and packed together do.
#[test]
fn deep_rows_need_not_be_aligned_or_evenly_spaced() {
    let (w, h) = (9u32, 5u32);
    let samples: Vec<u16> = (0..w * h * 3).map(|i| (i * 53 % 1024) as u16).collect();
    let packed: Vec<u8> = samples.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    let mut src = source(&packed, w, h, 3);
    src.bits = 10;
    let want = encoded(&src, &p).unwrap();
    let row = (w * 3 * 2) as usize;
    for (lead, stride) in [(1, row), (0, row + 1), (1, row + 3), (0, row + 2)] {
        // The rows `stride` bytes apart, `lead` bytes into a buffer whose
        // other bytes are no sample's.
        let mut bytes = vec![0xA5u8; lead + stride * h as usize];
        for y in 0..h as usize {
            bytes[lead + y * stride..][..row].copy_from_slice(&packed[y * row..][..row]);
        }
        let mut src = source(&bytes[lead..], w, h, 3);
        src.bits = 10;
        src.stride = stride;
        assert_eq!(
            encoded(&src, &p).unwrap(),
            want,
            "{lead} bytes in, rows {stride} apart"
        );
    }
}

/// Planar components of any sample type, precision and subsampling, off
/// the origin, encode and decode back.
#[test]
fn planar_components_encode() {
    let (x0, y0, w, h) = (3u32, 1u32, 17u32, 11u32);
    let size = |d: u32, lo: u32, n: u32| (lo + n).div_ceil(d) - lo.div_ceil(d);
    let a: Vec<u8> = (0..w * h).map(|i| (i * 7 % 256) as u8).collect();
    let (bw, bh) = (size(2, x0, w), size(2, y0, h));
    let b: Vec<i32> = (0..bw * bh)
        .map(|i| (i as i32 * 911 % 60_000) - 30_000)
        .collect();
    let c: Vec<i64> = (0..w * h)
        .map(|i| i64::from(i) * 1_000_003 % (1 << 37))
        .collect();
    let comp = |samples: *const c_void, size: usize, t: pnj2k_sample_type| {
        move |width: u32, height: u32, precision: u32, signed: bool, d: u32| {
            pnj2k_component_source {
                struct_size: size_of::<pnj2k_component_source>(),
                samples,
                size,
                stride: 0,
                sample_type: t as u32,
                width,
                height,
                precision,
                is_signed: u32::from(signed),
                dx: d,
                dy: d,
                reserved: 0,
            }
        }
    };
    let sources = [
        comp(
            a.as_ptr().cast(),
            a.len(),
            pnj2k_sample_type::PNJ2K_SAMPLES_U8,
        )(w, h, 8, false, 0),
        comp(
            b.as_ptr().cast(),
            b.len() * 4,
            pnj2k_sample_type::PNJ2K_SAMPLES_I32,
        )(bw, bh, 16, true, 2),
        comp(
            c.as_ptr().cast(),
            c.len() * 8,
            pnj2k_sample_type::PNJ2K_SAMPLES_I64,
        )(w, h, 37, false, 1),
    ];
    let image = pnj2k_components {
        struct_size: size_of::<pnj2k_components>(),
        width: w,
        height: h,
        x0,
        y0,
        components: sources.as_ptr(),
        count: 3,
    };
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, image, params and buffer.
    let s = unsafe { pnj2k_encode_components(enc.0, &raw const image, &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: the buffer the encode filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    let planes = pnj2k::Decoder::new()
        .decode_planes(&cs, &bytes, &pnj2k::DecodeRequest::new())
        .unwrap();
    let ps = planes.planes();
    assert_eq!(ps[1].get(3, 2), i64::from(b[(2 * bw + 3) as usize]));
    assert_eq!(ps[2].get(5, 7), c[(7 * w + 5) as usize]);
    assert_eq!(ps[0].get(16, 10), i64::from(a[(10 * w + 16) as usize]));
    // An unknown sample type, a stride of part of a sample, and no
    // components.
    let mut bad = sources;
    bad[0].sample_type = 6;
    let image_of = |s: &[pnj2k_component_source]| pnj2k_components {
        components: s.as_ptr(),
        count: s.len(),
        ..image
    };
    let mut buf = buffer();
    // SAFETY: valid encoder, image, params and buffer.
    let s = unsafe { pnj2k_encode_components(enc.0, &image_of(&bad), &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    let mut bad = sources;
    bad[1].stride = 6;
    // SAFETY: valid encoder, image, params and buffer.
    let s = unsafe { pnj2k_encode_components(enc.0, &image_of(&bad), &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    // SAFETY: valid encoder, image, params and buffer.
    let s = unsafe { pnj2k_encode_components(enc.0, &image_of(&[]), &raw const p, &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
}

/// Components of 8 bits, of 16 signed bits at half size, and of 37 bits,
/// coded losslessly.
fn three_depths() -> Vec<u8> {
    use pnj2k::encode::{PlanarImage, PlaneRef};
    let (w, h, bw, bh) = (18u32, 11u32, 9u32, 6u32);
    let a: Vec<u8> = (0..w * h).map(|i| (i * 4 % 256) as u8).collect();
    let b: Vec<i32> = (0..bw * bh)
        .map(|i| (i as i32 * 911 % 60_000) - 30_000)
        .collect();
    let c: Vec<i64> = (0..w * h)
        .map(|i| i64::from(i) * 1_000_003 % (1 << 37))
        .collect();
    let params = pnj2k::EncodeParams::builder().reversible(true);
    let components = [
        PlaneRef::new(&*a, w, h, w as usize),
        PlaneRef::new(&*b, bw, bh, bw as usize)
            .precision(16, true)
            .subsampling(2, 2),
        PlaneRef::new(&*c, w, h, w as usize).precision(37, false),
    ];
    pnj2k::Encoder::new(params.build().unwrap())
        .encode(&PlanarImage::new(w, h, &components))
        .unwrap()
}

/// The planes of `data` decoded with `flags`, held until freed, and each
/// one's description.
fn planes_of(dec: &Dec, data: &[u8], flags: u32) -> (*mut pnj2k_planes, Vec<pnj2k_plane>) {
    let mut p = params();
    p.flags = flags;
    let mut planes = null_mut();
    // SAFETY: a valid decoder, data, params and planes, which then hold as
    // many as they say.
    unsafe {
        let s = pnj2k_decode_planes(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const p,
            &raw mut planes,
        );
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let each = (0..pnj2k_planes_count(planes)).map(|i| {
            let mut p = plane();
            assert_eq!(pnj2k_planes_get(planes, i, &raw mut p), PNJ2K_OK);
            p
        });
        (planes, each.collect())
    }
}

/// Encodes plane `p` losslessly as the one component of an image, its
/// source made by copying the plane's fields, `sample_type` among them.
fn encode_plane(enc: &Enc, p: &pnj2k_plane) -> (pnj2k_status, pnj2k_buffer) {
    let one = pnj2k_component_source {
        struct_size: size_of::<pnj2k_component_source>(),
        samples: p.samples,
        size: p.stride * p.height as usize,
        stride: p.stride,
        sample_type: p.sample_type,
        width: p.width,
        height: p.height,
        precision: p.precision,
        is_signed: u32::from(p.is_signed),
        dx: 0,
        dy: 0,
        reserved: 0,
    };
    let image = pnj2k_components {
        struct_size: size_of::<pnj2k_components>(),
        width: p.width,
        height: p.height,
        x0: 0,
        y0: 0,
        components: &raw const one,
        count: 1,
    };
    let mut params = encode_params();
    params.flags = PNJ2K_ENCODE_REVERSIBLE;
    let mut buf = buffer();
    // SAFETY: a valid encoder, params and buffer, and an image whose
    // samples are the plane's, which its planes still hold.
    let s = unsafe {
        pnj2k_encode_components(enc.0, &raw const image, &raw const params, &raw mut buf)
    };
    (s, buf)
}

/// Each plane a decode gives of integer samples goes back to the encoder by
/// copying its fields, and decodes to the samples it held: the two sides
/// give a sample's type one number. An 8-bit plane's `int32_t` was once the
/// encoder's `uint8_t`, and encoded, with success, as another picture.
#[test]
fn decoded_planes_encode_again_by_copying_their_fields() {
    let (dec, enc) = (Dec::new(), Enc::new());
    // SAFETY: a plane of planes still held, whose rows lie `stride` bytes
    // apart.
    let samples = |p: &pnj2k_plane| unsafe {
        std::slice::from_raw_parts(p.samples.cast::<u8>(), p.stride * p.height as usize)
    };
    let (planes, each) = planes_of(&dec, &three_depths(), 0);
    assert_eq!(each.len(), 3);
    for (i, p) in each.iter().enumerate() {
        let (s, mut buf) = encode_plane(&enc, p);
        assert_eq!(s, PNJ2K_OK, "plane {i}: {}", enc.error());
        let (again, back) = planes_of(&dec, &contents(&buf), 0);
        assert_eq!(back[0].sample_type, p.sample_type, "plane {i}");
        assert!(
            samples(&back[0]) == samples(p),
            "plane {i} decodes to other samples"
        );
        // SAFETY: each freed once.
        unsafe {
            pnj2k_buffer_free(&raw mut buf);
            pnj2k_planes_free(again);
        }
    }
    // SAFETY: freed once.
    unsafe { pnj2k_planes_free(planes) };
}

/// A plane of floating-point samples, which the encoder does not take, is
/// refused by its type's name rather than read as integers.
#[test]
fn floating_point_planes_are_refused_by_the_encoder() {
    let (dec, enc) = (Dec::new(), Enc::new());
    let (planes, each) = planes_of(&dec, &three_depths(), PNJ2K_FLOAT_PLANES);
    let names = [
        "PNJ2K_SAMPLES_F32",
        "PNJ2K_SAMPLES_F32",
        "PNJ2K_SAMPLES_F64",
    ];
    assert_eq!(each.len(), names.len());
    for (i, (p, name)) in each.iter().zip(names).enumerate() {
        let (s, buf) = encode_plane(&enc, p);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "plane {i}");
        assert!(enc.error().contains(name), "plane {i}: {}", enc.error());
        assert!(buf.data.is_null(), "plane {i}");
    }
    // SAFETY: freed once.
    unsafe { pnj2k_planes_free(planes) };
}

/// The main header of a codestream of `components` components of
/// `precision` bits, `width` by `height`, with no tile-part: enough to
/// parse, and to ask a decode for its image.
fn header(width: u32, height: u32, components: u16, precision: u8) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let siz_len = 38 + 3 * components;
    b.extend_from_slice(&[0xFF, 0x51]);
    b.extend_from_slice(&siz_len.to_be_bytes());
    b.extend_from_slice(&[0, 0]);
    for v in [width, height, 0, 0, width, height, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&components.to_be_bytes());
    for _ in 0..components {
        b.extend_from_slice(&[precision - 1, 1, 1]);
    }
    b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    let e = precision;
    b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20]);
    b.extend_from_slice(&[e << 3, (e + 1) << 3, (e + 1) << 3, (e + 2) << 3]);
    // The SOT marker that ends the main header.
    b.extend_from_slice(&[0xFF, 0x90]);
    b
}

/// A main header of 77 bytes, and the SOT marker that ends it, claims four
/// 16-bit components 65,535 a side, a decode's pixels of 34 GB. The
/// decoder refuses them by the limit on decoded bytes before it asks its
/// allocator for anything.
#[test]
fn pixels_past_the_limit_are_refused_before_they_are_allocated() {
    let data = header(65_535, 65_535, 4, 16);
    assert_eq!(data.len(), 79);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: valid allocator, data and image.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &raw mut img);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(s, PNJ2K_LIMIT_EXCEEDED, "{}", dec.error());
            assert!(
                dec.error().contains("decoded bytes is 34358689800"),
                "{}",
                dec.error()
            );
        } else {
            assert_ne!(s, PNJ2K_OK);
        }
        assert!(img.pixels.is_null());
    };
    assert_eq!(c.allocs.load(Ordering::Relaxed), 0);

    // A limit the caller sets below a small image's pixels refuses them
    // the same way, on any machine.
    let data = sample(1);
    let mut limits = parse_params();
    limits.max_decoded_bytes = 63;
    let mut p = params();
    p.parse = &raw const limits;
    // SAFETY: valid allocator, data, params and image.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED, "{}", dec.error());
        assert!(img.pixels.is_null());
        // The rows' stride counts: 8 rows 64 bytes apart are 456 bytes.
        let mut wide = parse_params();
        wide.max_decoded_bytes = 400;
        p.parse = &raw const wide;
        img.stride = 64;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED, "{}", dec.error());
        assert!(dec.error().contains("is 456"), "{}", dec.error());
    };
    assert_eq!(c.allocs.load(Ordering::Relaxed), 0);
}

/// Pixels the decoder allocates are zero wherever the decode writes
/// nothing: an allocator's memory holds anything, and the bytes between
/// rows a stride leaves are handed to the caller with the rows.
#[test]
fn allocated_pixels_are_zero_between_rows() {
    /// Memory filled with 0xA5, as an allocator that reuses it may give.
    unsafe extern "C" fn dirty_alloc(user: *mut c_void, size: usize, align: usize) -> *mut c_void {
        // SAFETY: as `counting_alloc`'s contract.
        let p = unsafe { counting_alloc(user, size, align) };
        if !p.is_null() {
            // SAFETY: `counting_alloc` gave `size` writable bytes.
            unsafe { p.cast::<u8>().write_bytes(0xA5, size) };
        }
        p
    }
    let c = Counting::default();
    let mut a = allocator(&c);
    a.allocate = Some(dirty_alloc);
    // SAFETY: valid allocator, data, params and images.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        // An 8-bit image at half size: 4 by 4, in rows 8 bytes apart.
        let data = sample(1);
        let mut p = params();
        p.reduce = 1;
        let mut img = owned_image();
        img.stride = 8;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.width, img.height, img.stride, img.size), (4, 4, 8, 28));
        let bytes = std::slice::from_raw_parts(img.pixels, img.size);
        for (y, row) in bytes.chunks(8).enumerate() {
            assert_eq!(&row[..4], [128; 4], "row {y}");
            assert!(row[4..].iter().all(|&v| v == 0), "row {y}: {row:?}");
        }
        pnj2k_image_free(&raw mut img);

        // A 16-bit image the same way: samples 6 bytes apart.
        let mut p = params();
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY16 as u32;
        let mut img = owned_image();
        img.stride = 22;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &raw const p, &raw mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.stride, img.size), (22, 7 * 22 + 16));
        let bytes = std::slice::from_raw_parts(img.pixels, img.size);
        for (y, row) in bytes.chunks(22).enumerate() {
            assert!(row[16..].iter().all(|&v| v == 0), "row {y}: {row:?}");
        }
        pnj2k_image_free(&raw mut img);
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// Planes copied into a caller's allocator's memory are held beside the
/// planes they are copied from, the largest of them twice at once, and
/// that counts toward the limit on decoded bytes: a limit the decode
/// itself just fits refuses the copy before the allocator is asked for
/// anything, and one with room for it takes it.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn plane_copies_count_toward_the_limit() {
    let (w, h) = (384u32, 384u32);
    let px: Vec<u8> = (0..w * h).map(|i| (i * 7 % 251) as u8).collect();
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.flags = PNJ2K_ENCODE_REVERSIBLE;
    let data = encoded(&source(&px, w, h, 1), &p).unwrap();
    let plane_bytes = (w * h) as usize * size_of::<i32>();
    let decode = |alloc: *const pnj2k_allocator, limit: u64| {
        let mut limits = parse_params();
        limits.max_decoded_bytes = limit;
        let mut p = params();
        p.parse = &raw const limits;
        let mut planes = null_mut();
        // SAFETY: a valid allocator or NULL, data, params and planes.
        unsafe {
            let dec = Dec(pnj2k_decoder_new(alloc));
            let s = pnj2k_decode_planes(
                dec.0,
                data.as_ptr(),
                data.len(),
                &raw const p,
                &raw mut planes,
            );
            (s, planes, dec.error())
        }
    };
    // The least limit the decode fits, with the system's allocator.
    let (mut refused, mut fits) = (plane_bytes as u64, 1u64 << 30);
    while fits - refused > 1 {
        let mid = refused + (fits - refused) / 2;
        let (s, planes, _) = decode(null(), mid);
        // SAFETY: planes from a decode, or NULL.
        unsafe { pnj2k_planes_free(planes) };
        if s == PNJ2K_OK {
            fits = mid;
        } else {
            assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
            refused = mid;
        }
    }
    assert!(
        fits < 2 * plane_bytes as u64,
        "the decode's working memory, {} bytes, hides the copy's",
        fits - plane_bytes as u64
    );
    let c = Counting::default();
    let a = allocator(&c);
    let (s, planes, error) = decode(&raw const a, fits);
    assert_eq!(s, PNJ2K_LIMIT_EXCEEDED, "{error}");
    assert!(planes.is_null());
    assert!(
        error.contains(&format!("decoded bytes is {}", 2 * plane_bytes)),
        "{error}"
    );
    assert_eq!(c.allocs.load(Ordering::Relaxed), 0);

    let (s, planes, error) = decode(&raw const a, 2 * plane_bytes as u64);
    assert_eq!(s, PNJ2K_OK, "{error}");
    assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
    assert_eq!(c.live.load(Ordering::Relaxed), plane_bytes);
    let mut pl = plane();
    // SAFETY: planes from a decode, freed once.
    unsafe {
        assert_eq!(pnj2k_planes_get(planes, 0, &raw mut pl), PNJ2K_OK);
        let samples = std::slice::from_raw_parts(pl.samples.cast::<i32>(), px.len());
        assert!(samples.iter().zip(&px).all(|(&s, &v)| s == i32::from(v)));
        pnj2k_planes_free(planes);
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// A buffer that claims a release function and bytes but no capacity is
/// no allocation of an encode's, which gives at least a byte: freeing it
/// clears it and releases nothing.
#[test]
fn a_buffer_of_no_capacity_releases_nothing() {
    unsafe extern "C" fn counted(user: *mut c_void, _: *mut c_void, _: usize, _: usize) {
        // SAFETY: the test passes a counter.
        unsafe { &*user.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
    }
    let calls = AtomicUsize::new(0);
    let mut byte = 0u8;
    let mut buf = pnj2k_buffer {
        data: &raw mut byte,
        len: 0,
        capacity: 0,
        release: Some(counted),
        release_user: ptr::from_ref(&calls).cast_mut().cast(),
        ..buffer()
    };
    // SAFETY: a buffer whose struct_size is set; nothing is released.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(buf.data.is_null() && buf.release.is_none() && buf.release_user.is_null());

    // With a capacity, it is released once.
    let mut buf = pnj2k_buffer {
        data: &raw mut byte,
        len: 1,
        capacity: 1,
        release: Some(counted),
        release_user: ptr::from_ref(&calls).cast_mut().cast(),
        ..buffer()
    };
    // SAFETY: as above; the release function frees nothing.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(buf.data.is_null() && buf.capacity == 0);
}

/// Every plane's samples lie on `PNJ2K_ALIGNMENT`, as the pixels of an
/// image and the bytes of an encode do, whichever allocator gave them: the
/// system's, or mimalloc in its place, gives a few samples less.
#[test]
fn plane_samples_lie_on_the_alignment() {
    let data = sample(3);
    let dec = Dec::new();
    let mut held = Vec::new();
    let mut pl = plane();
    for round in 0..24u32 {
        let mut p = params();
        // Planes of 4 to 12 bytes of `int32_t` or `float`.
        (p.region_width, p.region_height) = (1 + round % 3, 1);
        p.flags = if round % 2 == 0 {
            0
        } else {
            PNJ2K_FLOAT_PLANES
        };
        let mut planes = null_mut();
        // SAFETY: valid decoder, data, params and planes.
        unsafe {
            let s = pnj2k_decode_planes(
                dec.0,
                data.as_ptr(),
                data.len(),
                &raw const p,
                &raw mut planes,
            );
            assert_eq!(s, PNJ2K_OK, "{}", dec.error());
            assert_eq!(pnj2k_planes_count(planes), 3);
            for i in 0..3 {
                assert_eq!(pnj2k_planes_get(planes, i, &raw mut pl), PNJ2K_OK);
                assert_eq!((pl.width, pl.height), (p.region_width, 1));
                assert!(
                    pl.samples.addr().is_multiple_of(PNJ2K_ALIGNMENT),
                    "round {round}, plane {i}: samples at {:p}",
                    pl.samples
                );
                for x in 0..pl.width as usize {
                    if p.flags == 0 {
                        assert_eq!(*pl.samples.cast::<i32>().add(x), 128);
                    } else {
                        assert_eq!(*pl.samples.cast::<f32>().add(x), 128.0);
                    }
                }
            }
        };
        // Held, so that the next decode's planes lie elsewhere.
        held.push(planes);
    }
    for planes in held {
        // SAFETY: planes from a decode, freed once.
        unsafe { pnj2k_planes_free(planes) };
    }
}

/// Pixels the decoder allocated go back to its allocator where the call
/// fails once they are decoded, as where the decode fails: here an image
/// whose `struct_size` is no longer one the library takes by the time the
/// call writes it.
#[test]
fn a_decode_that_fails_once_decoded_gives_its_pixels_back() {
    thread_local! {
        static IMAGE: std::cell::Cell<*mut pnj2k_image> =
            const { std::cell::Cell::new(null_mut()) };
    }
    /// Allocates, and spoils the image the decode is to fill.
    unsafe extern "C" fn spoiling_alloc(
        user: *mut c_void,
        size: usize,
        align: usize,
    ) -> *mut c_void {
        // SAFETY: the test's image, which outlives the decode.
        unsafe { (*IMAGE.get()).struct_size = 0 };
        // SAFETY: as `counting_alloc`'s contract.
        unsafe { counting_alloc(user, size, align) }
    }
    let data = sample(1);
    let c = Counting::default();
    let mut a = allocator(&c);
    a.allocate = Some(spoiling_alloc);
    let mut img = owned_image();
    let image = &raw mut img;
    IMAGE.set(image);
    // SAFETY: valid allocator, data and image.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), image);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", dec.error());
        assert!((*image).pixels.is_null() && (*image).release.is_none());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 0);
    };
    assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
}

/// A struct as a program built against a later header lays it out: this
/// library's, and a field it does not have.
#[repr(C)]
struct Later<T> {
    known: T,
    later: u64,
}

/// An image and a buffer of a later header's size are freed whatever their
/// later fields hold: a free reads only the fields it knows, and leaves the
/// rest as they are.
#[test]
fn frees_take_a_later_headers_struct_whatever_its_later_fields_hold() {
    let data = sample(1);
    let c = Counting::default();
    let a = allocator(&c);
    let mut img = Later {
        known: pnj2k_image {
            struct_size: size_of::<Later<pnj2k_image>>(),
            ..owned_image()
        },
        later: 0,
    };
    let image = (&raw mut img).cast::<pnj2k_image>();
    // SAFETY: valid allocator, data and image, of the size it gives.
    unsafe {
        let dec = Dec(pnj2k_decoder_new(&raw const a));
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), image);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(c.live.load(Ordering::Relaxed), 64);
        (*image.cast::<Later<pnj2k_image>>()).later = 7;
        pnj2k_image_free(image);
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
    assert!(img.known.pixels.is_null() && img.known.release.is_none());
    assert_eq!((img.known.capacity, img.later), (0, 7));

    let px = gradient(8, 8, false);
    let mut buf = Later {
        known: pnj2k_buffer {
            struct_size: size_of::<Later<pnj2k_buffer>>(),
            ..buffer()
        },
        later: 0,
    };
    let buffer = (&raw mut buf).cast::<pnj2k_buffer>();
    // SAFETY: valid allocator, source and buffer, of the size it gives.
    unsafe {
        let enc = Enc(pnj2k_encoder_new(&raw const a));
        let s = pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), buffer);
        assert_eq!(s, PNJ2K_OK, "{}", enc.error());
        assert_ne!(c.live.load(Ordering::Relaxed), 0);
        (*buffer.cast::<Later<pnj2k_buffer>>()).later = 7;
        pnj2k_buffer_free(buffer);
    };
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
    assert!(buf.known.data.is_null() && buf.known.release.is_none());
    assert_eq!((buf.known.capacity, buf.later), (0, 7));
    assert_eq!(*c.mismatches.lock().unwrap(), []);
}

/// Ranges of no bytes overlap nothing, wherever they lie, and a resize to
/// no samples is refused as one, not as an output inside its source.
#[test]
fn ranges_of_no_bytes_overlap_nothing() {
    use crate::ffi::overlap;
    let mut px = [9u8; 64];
    let start = px.as_mut_ptr();
    // SAFETY: inside the 64 bytes.
    let inside = unsafe { start.add(8) };
    assert!(overlap(inside, 8, start, 64) && overlap(start, 64, inside, 1));
    assert!(!overlap(start, 8, inside, 8));
    assert!(!overlap(inside, 0, start, 64) && !overlap(start, 64, inside, 0));

    let enc = Enc::new();
    let src = pnj2k_source {
        pixels: start,
        size: 64,
        ..source(&[], 8, 8, 1)
    };
    let mut img = pnj2k_image {
        pixels: inside,
        size: 0,
        ..owned_image()
    };
    // SAFETY: valid encoder and source; an image of no bytes.
    let s = unsafe { pnj2k_resize(enc.0, &raw const src, 0, 4, 0, &raw mut img) };
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{}", enc.error());
}

/// An array a `fields` bit names with a count of 0 is an empty list, NULL
/// or not, as c-api.md says: the encode is that of the bit not set, but
/// for layers, where no layers is an invalid request. `roi`, which has no
/// count, is the one pointer refused NULL for its bit.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn named_arrays_of_no_elements_are_empty_lists() {
    let px = gradient(16, 16, false);
    let src = source(&px, 16, 16, 3);
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    let plain = encoded(&src, &p).unwrap();
    for bit in [
        PNJ2K_CS_PRECINCTS,
        PNJ2K_CS_PROGRESSION_CHANGES,
        PNJ2K_CS_COMPONENTS,
        PNJ2K_CS_COMMENTS,
        PNJ2K_CS_REGISTRATION,
    ] {
        let mut c = codestream_params();
        c.fields = bit;
        p.codestream = &raw const c;
        assert_eq!(encoded(&src, &p), Ok(plain.clone()), "{bit:#x}");
    }
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_LAYERS;
    p.codestream = &raw const c;
    assert_eq!(encoded(&src, &p).unwrap_err().0, PNJ2K_INVALID_REQUEST);
    c.fields = PNJ2K_CS_ROI;
    p.codestream = &raw const c;
    assert_eq!(encoded(&src, &p).unwrap_err().0, PNJ2K_INVALID_ARGUMENT);
}

/// What a NULL pointer means where the header gives it a meaning, its
/// counts 0: no mask and every component for a region of interest, no
/// profile and no palette for a JP2 header. With a count it is refused
/// (`a_null_pointer_with_a_count_is_refused`). A component whose buffer
/// holds less than one sample is refused as too short, NULL or not.
#[test]
fn null_pointers_the_header_gives_a_meaning_are_taken() {
    let px = gradient(16, 16, false);
    let src = source(&px, 16, 16, 3);
    let rects = [2u32, 2, 4, 4];
    let roi = pnj2k_roi {
        struct_size: size_of::<pnj2k_roi>(),
        rects: rects.as_ptr(),
        rect_count: 1,
        mask: null(),
        mask_width: 0,
        mask_height: 0,
        components: null(),
        component_count: 0,
    };
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_ROI;
    c.roi = &raw const roi;
    let j = jp2_params();
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.codestream = &raw const c;
    p.jp2 = &raw const j;
    let bytes = encoded(&src, &p).unwrap();
    assert_eq!(bytes[4..8], *b"jP  ");

    let short = pnj2k_component_source {
        struct_size: size_of::<pnj2k_component_source>(),
        samples: null(),
        size: 1,
        stride: 0,
        sample_type: pnj2k_sample_type::PNJ2K_SAMPLES_U16 as u32,
        width: 1,
        height: 1,
        precision: 12,
        is_signed: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    };
    let image = pnj2k_components {
        struct_size: size_of::<pnj2k_components>(),
        width: 1,
        height: 1,
        x0: 0,
        y0: 0,
        components: &raw const short,
        count: 1,
    };
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, image and buffer; the component's samples are
    // too few to be read.
    let s = unsafe { pnj2k_encode_components(enc.0, &raw const image, null(), &raw mut buf) };
    assert_eq!(s, PNJ2K_INVALID_IMAGE, "{}", enc.error());
    assert!(buf.data.is_null());
}

/// Guard bits run from 0 to 7: the fewest a codestream carries, which the
/// encoder raises to what its code-blocks need.
#[test]
fn guard_bits_are_0_to_7() {
    let px = gradient(16, 16, false);
    let src = source(&px, 16, 16, 3);
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_GUARD_BITS;
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    for bits in [0, 1, 7] {
        c.guard_bits = bits;
        p.codestream = &raw const c;
        encoded(&src, &p).unwrap();
    }
    c.guard_bits = 8;
    p.codestream = &raw const c;
    let (s, m) = encoded(&src, &p).unwrap_err();
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{m}");
    assert!(m.contains("guard bits"), "{m}");
}

/// A transcoder freed when the test ends.
struct Tr(*mut pnj2k_transcoder);

impl Tr {
    fn new() -> Self {
        // SAFETY: NULL asks for the system allocator.
        Self(unsafe { pnj2k_transcoder_new(null()) })
    }

    fn error(&self) -> String {
        // SAFETY: a live transcoder; the string is read before the next call.
        unsafe { CStr::from_ptr(pnj2k_transcoder_last_error(self.0)) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Tr {
    fn drop(&mut self) {
        // SAFETY: made by `pnj2k_transcoder_new`, freed once.
        unsafe { pnj2k_transcoder_free(self.0) };
    }
}

fn transcode_params() -> pnj2k_transcode_params {
    pnj2k_transcode_params {
        struct_size: size_of::<pnj2k_transcode_params>(),
        layers: 0,
        magnitude_bound: 0,
        threads: 0,
        reserved: 0,
        pool: null(),
    }
}

fn transcode_report() -> pnj2k_transcode_report {
    pnj2k_transcode_report {
        struct_size: size_of::<pnj2k_transcode_report>(),
        code_blocks: 0,
        passes_dropped: 0,
        code_blocks_dropping: 0,
        extra_ht_sets: 0,
        code_blocks_inexact: 0,
        layers_held: 0,
        layers: 0,
        magnitude_bound: 0,
        repairs: 0,
    }
}

/// What a report holds before a transcode fills it, which a failed one
/// leaves.
const UNFILLED: u64 = 0xA5A5;

/// The bytes and report of a transcode by `tr` of `cs`, parsed from
/// `data`, with `params` (NULL for the defaults); or the status and
/// message of its failure, which is checked to leave the buffer and the
/// report as they were.
fn transcoded(
    tr: &Tr,
    cs: &Cs,
    data: &[u8],
    params: *const pnj2k_transcode_params,
) -> Result<(Vec<u8>, pnj2k_transcode_report), (pnj2k_status, String)> {
    let mut buf = buffer();
    let mut report = transcode_report();
    report.passes_dropped = UNFILLED;
    // SAFETY: a live transcoder and codestream, the data it was parsed
    // from, parameters NULL or valid, and a buffer and a report.
    let s = unsafe {
        pnj2k_transcode(
            tr.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            params,
            &raw mut buf,
            &raw mut report,
        )
    };
    if s != PNJ2K_OK {
        assert!(
            buf.data.is_null() && buf.release.is_none(),
            "a failed transcode filled its buffer"
        );
        assert_eq!(
            report.passes_dropped, UNFILLED,
            "a failed transcode filled its report"
        );
        return Err((s, tr.error()));
    }
    assert_eq!(tr.error(), "");
    let bytes = contents(&buf);
    // SAFETY: the buffer the transcode filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
    Ok((bytes, report))
}

/// The bytes and report of the Rust transcoder's transcode, with `params`,
/// of `data` parsed in `mode`.
fn rust_transcoded(
    data: &[u8],
    mode: pnj2k::Mode,
    params: pnj2k::transcode::TranscodeParams,
) -> Result<(Vec<u8>, pnj2k::transcode::TranscodeReport), pnj2k::Error> {
    let cs = pnj2k::Codestream::parse(data, mode)?;
    let mut out = Vec::new();
    let report = pnj2k::transcode::Transcoder::new(params).transcode_into(&cs, data, &mut out)?;
    Ok((out, report))
}

/// A report's values, in the order the struct holds them.
fn report_values(r: &pnj2k_transcode_report) -> [u64; 9] {
    [
        r.code_blocks,
        r.passes_dropped,
        r.code_blocks_dropping,
        r.extra_ht_sets,
        r.code_blocks_inexact,
        r.layers_held.into(),
        r.layers.into(),
        r.magnitude_bound.into(),
        r.repairs.into(),
    ]
}

/// The values of the Rust transcoder's report, as `report_values` orders
/// them.
fn rust_report_values(r: &pnj2k::transcode::TranscodeReport) -> [u64; 9] {
    [
        r.code_blocks,
        r.passes_dropped,
        r.code_blocks_dropping,
        r.extra_ht_sets,
        r.code_blocks_inexact,
        r.layers_held.into(),
        r.layers.into(),
        r.magnitude_bound.into(),
        r.repairs.bits().into(),
    ]
}

/// A transcode through the C API gives the bytes, the report and the
/// warnings of the Rust transcoder's, with each form of layers and a
/// magnitude bound or none, of a codestream of several layers and of a JP2 file, which
/// becomes a JPH file; NULL parameters are the defaults, one layer.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn transcodes_give_the_rust_transcoders_bytes_and_report() {
    use pnj2k::transcode::{Layers, TranscodeParams};
    use pnj2k_transcode_layers::{
        PNJ2K_TRANSCODE_LAYERS_EXACT, PNJ2K_TRANSCODE_LAYERS_KEPT, PNJ2K_TRANSCODE_LAYERS_ONE,
    };
    let (w, h) = (128u32, 96u32);
    let px = gradient(w, h, true);
    let src = source(&px, w, h, 4);
    // Second Life's upload profile, whose layers are several.
    let part1 = encoded(&src, &encode_params()).unwrap();
    let j = jp2_params();
    let mut p = encode_params();
    p.jp2 = &raw const j;
    let jp2 = encoded(&src, &p).unwrap();
    assert_eq!(jp2[4..8], *b"jP  ");
    let tr = Tr::new();
    for (data, file) in [(&part1, false), (&jp2, true)] {
        let dec = Dec::new();
        let cs = Cs::parse(&dec, data);
        let (bytes, report) = transcoded(&tr, &cs, data, null()).unwrap();
        let (want, r) =
            rust_transcoded(data, pnj2k::Mode::Lenient, TranscodeParams::new()).unwrap();
        assert!(bytes == want, "NULL parameters, a JP2 file {file}");
        assert_eq!(report_values(&report), rust_report_values(&r));
        assert_warnings(&tr, &r.warnings, "NULL parameters");
        assert_eq!(report.layers, 1);
        assert!(report.layers_held > 2, "{} layers", report.layers_held);
        let out = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
        assert_eq!(out.jp2_header().is_some_and(|h| h.jph), file);
        for (layers, form) in [
            (PNJ2K_TRANSCODE_LAYERS_ONE, Layers::One),
            (PNJ2K_TRANSCODE_LAYERS_KEPT, Layers::Kept),
            (PNJ2K_TRANSCODE_LAYERS_EXACT, Layers::Exact),
        ] {
            for bound in [0u32, 8, 20, 74] {
                let mut tp = transcode_params();
                (tp.layers, tp.magnitude_bound) = (layers as u32, bound);
                let (bytes, report) = transcoded(&tr, &cs, data, &raw const tp).unwrap();
                let params = TranscodeParams::new()
                    .layers(form)
                    .magnitude_bound((bound != 0).then_some(bound as u8));
                let (want, r) = rust_transcoded(data, pnj2k::Mode::Lenient, params).unwrap();
                let what = format!("{form:?}, a bound of {bound}, a JP2 file {file}");
                assert!(bytes == want, "{what}");
                assert_eq!(report_values(&report), rust_report_values(&r), "{what}");
                assert_warnings(&tr, &r.warnings, &what);
                if bound != 0 {
                    assert!(report.magnitude_bound <= bound, "{what}");
                }
            }
        }
    }
}

/// A transcode spread over threads, the transcoder's own or a pool's, kept
/// or lent, gives the bytes and the report of one on the caller's thread.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn threads_transcode_as_the_callers_thread_does() {
    use pnj2k_transcode_layers::{PNJ2K_TRANSCODE_LAYERS_EXACT, PNJ2K_TRANSCODE_LAYERS_ONE};
    // A tile of more samples than a transcode keeps to its caller's thread.
    let (w, h) = (256u32, 256u32);
    let px = gradient(w, h, true);
    let data = encoded(&source(&px, w, h, 4), &encode_params()).unwrap();
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let tr = Tr::new();
    for layers in [PNJ2K_TRANSCODE_LAYERS_ONE, PNJ2K_TRANSCODE_LAYERS_EXACT] {
        let mut alone = transcode_params();
        alone.layers = layers as u32;
        let (want, report) = transcoded(&tr, &cs, &data, &raw const alone).unwrap();
        let want_report = report_values(&report);
        for threads in [2, 4, 64] {
            let mut p = alone;
            p.threads = threads;
            let (got, r) = transcoded(&tr, &cs, &data, &raw const p).unwrap();
            let what = format!("{layers:?}, {threads} threads");
            assert!(got == want, "{what}");
            assert_eq!(report_values(&r), want_report, "{what}");
        }
        for keep in [true, false] {
            for size in [1, 3] {
                let pool = Pool::new(size, keep);
                for threads in [0, 1, 2, 16] {
                    let mut p = alone;
                    (p.pool, p.threads) = (pool.0.cast_const(), threads);
                    let (got, r) = transcoded(&tr, &cs, &data, &raw const p).unwrap();
                    let what =
                        format!("{layers:?}, a pool of {size} kept {keep}, {threads} threads");
                    assert!(got == want, "{what}");
                    assert_eq!(report_values(&r), want_report, "{what}");
                }
            }
        }
    }
}

/// A codestream parsed in strict mode is transcoded strictly: a colour
/// transform named for one component, which a lenient transcode writes as
/// none, is refused as `PNJ2K_STRICT` with the warning the Rust
/// transcoder's refusal names; parsed leniently, it gives the Rust
/// transcoder's bytes.
#[test]
fn a_strict_codestream_is_transcoded_strictly() {
    use pnj2k::transcode::TranscodeParams;
    let mut data = sample(1);
    let cod = data
        .windows(2)
        .position(|m| m == [0xFF, 0x52])
        .expect("a COD marker segment");
    // SGcod's multiple component transformation, after the marker, Lcod,
    // Scod, the progression and the layers.
    data[cod + 8] = 1;
    let dec = Dec::new();
    let tr = Tr::new();
    let lenient = Cs::parse(&dec, &data);
    let (bytes, _) = transcoded(&tr, &lenient, &data, null()).unwrap();
    let (want, _) = rust_transcoded(&data, pnj2k::Mode::Lenient, TranscodeParams::new()).unwrap();
    assert!(bytes == want);
    let mut strict = parse_params();
    strict.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
    let mut cs = null_mut();
    // SAFETY: valid decoder, data, params and out pointer.
    let s = unsafe {
        pnj2k_codestream_parse(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const strict,
            &raw mut cs,
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    let cs = Cs(cs);
    let (s, message) = transcoded(&tr, &cs, &data, null()).unwrap_err();
    assert_eq!(s, PNJ2K_STRICT, "{message}");
    let Err(pnj2k::Error::Strict(warning)) =
        rust_transcoded(&data, pnj2k::Mode::Strict, TranscodeParams::new())
    else {
        panic!("the Rust transcoder takes the codestream strictly");
    };
    assert_eq!(message, warning.to_string());
}

/// What a transcode refuses of its arguments, before it writes anything:
/// a struct of a size no header gives, a reserved field set, a value a
/// field does not name or its type cannot hold, which are invalid
/// arguments, and a bound the codec refuses, an invalid request; a newer
/// header's structs are taken where their later fields are zero, and a
/// report's later fields are written zero. The codec's own refusals keep their
/// statuses: other data, a prefix that holds no layer whole. An HTJ2K
/// codestream passes through as it is.
#[test]
#[expect(
    clippy::items_after_statements,
    reason = "each newer struct stands beside the case it is for"
)]
fn transcode_arguments_are_checked() {
    let data = sample(1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let tr = Tr::new();
    let refused = |p: &pnj2k_transcode_params| transcoded(&tr, &cs, &data, p).unwrap_err();
    for (size, mention) in [(24, "struct_size is 24"), (36, "not a multiple")] {
        let p = pnj2k_transcode_params {
            struct_size: size,
            ..transcode_params()
        };
        let (s, m) = refused(&p);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{m}");
        assert!(m.contains(mention), "{m}");
    }
    let cases = [
        (
            pnj2k_transcode_params {
                reserved: 1,
                ..transcode_params()
            },
            PNJ2K_INVALID_ARGUMENT,
            "pnj2k_transcode_params.reserved is not zero",
        ),
        (
            pnj2k_transcode_params {
                layers: 3,
                ..transcode_params()
            },
            PNJ2K_INVALID_ARGUMENT,
            "layers 3 is not a pnj2k_transcode_layers",
        ),
        (
            pnj2k_transcode_params {
                magnitude_bound: 7,
                ..transcode_params()
            },
            PNJ2K_INVALID_REQUEST,
            "a magnitude bound of 7",
        ),
        (
            pnj2k_transcode_params {
                magnitude_bound: 75,
                ..transcode_params()
            },
            PNJ2K_INVALID_REQUEST,
            "a magnitude bound of 75",
        ),
        (
            pnj2k_transcode_params {
                magnitude_bound: 256,
                ..transcode_params()
            },
            PNJ2K_INVALID_ARGUMENT,
            "magnitude_bound is 256, past its range",
        ),
    ];
    for (p, status, mention) in cases {
        let (s, m) = refused(&p);
        assert_eq!(s, status, "{m}");
        assert!(m.contains(mention), "{m}");
    }

    // A newer header's parameters: taken where the fields this library
    // does not know are zero, refused otherwise.
    #[repr(C)]
    struct NewerParams {
        params: pnj2k_transcode_params,
        later: u64,
    }
    let mut newer = NewerParams {
        params: transcode_params(),
        later: 0,
    };
    newer.params.struct_size = size_of::<NewerParams>();
    transcoded(&tr, &cs, &data, (&raw const newer).cast()).unwrap();
    newer.later = 1;
    let (s, m) = transcoded(&tr, &cs, &data, (&raw const newer).cast()).unwrap_err();
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(m.contains("does not have"), "{m}");

    // A report of a size no header gives is refused before the transcode,
    // and a newer header's has its later fields written zero, and its
    // repairs those of an undamaged codestream, none.
    let mut buf = buffer();
    let mut report = transcode_report();
    report.struct_size = 8;
    // SAFETY: a live transcoder and codestream, its data, and a buffer and
    // a report whose size is refused before anything past it is read.
    let s = unsafe {
        pnj2k_transcode(
            tr.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            null(),
            &raw mut buf,
            &raw mut report,
        )
    };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(buf.data.is_null());
    #[repr(C)]
    struct NewerReport {
        report: pnj2k_transcode_report,
        later: [u64; 2],
    }
    let mut newer = NewerReport {
        report: transcode_report(),
        later: [!0, !0],
    };
    newer.report.struct_size = size_of::<NewerReport>();
    newer.report.repairs = 0xAAAA;
    // SAFETY: as above, the report the whole struct's pointer.
    let s = unsafe {
        pnj2k_transcode(
            tr.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            null(),
            &raw mut buf,
            (&raw mut newer).cast(),
        )
    };
    assert_eq!(s, PNJ2K_OK, "{}", tr.error());
    assert_eq!((newer.report.repairs, newer.later), (0, [0, 0]));
    assert_eq!(newer.report.struct_size, size_of::<NewerReport>());
    assert_eq!(newer.report.layers, 1);
    let ht = contents(&buf);
    // A buffer still holding the bytes is refused, and keeps them.
    let held = buf.data;
    // SAFETY: as above.
    let s = unsafe {
        pnj2k_transcode(
            tr.0,
            cs.0,
            data.as_ptr(),
            data.len(),
            null(),
            &raw mut buf,
            null_mut(),
        )
    };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(tr.error().contains("pnj2k_buffer_free"), "{}", tr.error());
    assert_eq!(buf.data, held);
    // SAFETY: the buffer the transcode filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };

    // Data other than the codestream's.
    let other = sample(3);
    let (s, _) = transcoded(&tr, &cs, &other, null()).unwrap_err();
    assert_eq!(s, PNJ2K_DATA_MISMATCH);
    // A prefix that holds no layer whole: its tile-part's data cut.
    let cut = &data[..data.len() - 6];
    let short = Cs::parse(&dec, cut);
    let (s, m) = transcoded(&tr, &short, cut, null()).unwrap_err();
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{m}");
    // An HTJ2K codestream, which passes through as it is.
    let parsed = Cs::parse(&dec, &ht);
    let (bytes, _) = transcoded(&tr, &parsed, &ht, null()).unwrap();
    assert!(bytes == ht);
    // So does a prefix of it that holds no layer whole, counted as none.
    let cut = &ht[..ht.len() - 6];
    let short = Cs::parse(&dec, cut);
    let (bytes, report) = transcoded(&tr, &short, cut, null()).unwrap();
    assert!(bytes == cut);
    assert_eq!((report.layers_held, report.layers), (0, 1));
}

/// A transcode's bytes come from the transcoder's allocator, and
/// `pnj2k_buffer_free` gives them back; an allocator that refuses them is
/// `PNJ2K_OUT_OF_MEMORY`, which leaves the buffer as it was; a malformed
/// one makes no transcoder.
#[test]
fn transcodes_take_memory_from_the_allocator_and_give_it_back() {
    let data = sample(1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let c = Counting::default();
    let a = allocator(&c);
    // SAFETY: a valid allocator that outlives the transcoder.
    let tr = Tr(unsafe { pnj2k_transcoder_new(&raw const a) });
    let (bytes, _) = transcoded(&tr, &cs, &data, null()).unwrap();
    assert_eq!(bytes[..2], [0xFF, 0x4F]);
    assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
    assert_eq!(c.frees.load(Ordering::Relaxed), 1);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
    assert!(c.mismatches.lock().unwrap().is_empty());
    let refusing = Counting {
        refuse: true,
        ..Counting::default()
    };
    let a = allocator(&refusing);
    // SAFETY: as above.
    let tr = Tr(unsafe { pnj2k_transcoder_new(&raw const a) });
    let (s, m) = transcoded(&tr, &cs, &data, null()).unwrap_err();
    assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
    assert!(m.contains("NULL"), "{m}");
    let half = pnj2k_allocator {
        allocate: None,
        ..allocator(&c)
    };
    // SAFETY: the allocator is checked and refused.
    assert!(unsafe { pnj2k_transcoder_new(&raw const half) }.is_null());
}

/// A transcode of a prefix warns of its truncation, as a decode of it
/// does, in a `pnj2k_warning` of a decode's kind and message; the warnings
/// last until the next call on the transcoder, which forgets them where it
/// fails.
#[test]
fn a_prefixs_transcode_warns_of_its_truncation() {
    let data = sample(1);
    let cut = &data[..data.len() - 2];
    let dec = Dec::new();
    let cs = Cs::parse(&dec, cut);
    let tr = Tr::new();
    let (_, report) = transcoded(&tr, &cs, cut, null()).unwrap();
    assert_eq!(report.layers_held, 1);
    let mut w = warning();
    // SAFETY: a live transcoder and a warning; the message is read before
    // the next call.
    unsafe {
        assert_eq!(pnj2k_transcoder_warning_count(tr.0), 1);
        assert_eq!(pnj2k_transcoder_warning(tr.0, 0, &raw mut w), PNJ2K_OK);
        assert_eq!(w.kind, pnj2k_warning_kind::PNJ2K_WARNING_TRUNCATED as u32);
        assert_eq!(
            CStr::from_ptr(w.message).to_str().unwrap(),
            pnj2k::Warning::Truncated.to_string()
        );
        assert_eq!(
            pnj2k_transcoder_warning(tr.0, 1, &raw mut w),
            PNJ2K_INVALID_ARGUMENT
        );
    };
    let (s, _) = transcoded(&tr, &cs, &data[..4], null()).unwrap_err();
    assert_eq!(s, PNJ2K_DATA_MISMATCH);
    // SAFETY: a live transcoder.
    assert_eq!(unsafe { pnj2k_transcoder_warning_count(tr.0) }, 0);
}

/// Each function of the transcoder's that takes a pointer, given NULL: a
/// NULL transcoder, codestream, data with a length or buffer is
/// `PNJ2K_INVALID_ARGUMENT`; NULL parameters are the defaults and a NULL
/// report none; NULL is no transcoder's warnings, and its free does
/// nothing.
#[test]
fn transcoder_null_pointers_are_refused() {
    let data = sample(1);
    let (p, n) = (data.as_ptr(), data.len());
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data[..n - 2]);
    let whole = Cs::parse(&dec, &data);
    let tr = Tr::new();
    let mut out = buffer();
    let mut report = transcode_report();
    let mut w = warning();
    // SAFETY: every call passes NULL where it is checked, and otherwise a
    // live transcoder, codestream and structs.
    unsafe {
        assert_eq!(
            pnj2k_transcode_data(null_mut(), p, n, null(), null(), &raw mut out, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_transcode_data(tr.0, null(), n, null(), null(), &raw mut out, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_transcode_data(tr.0, p, n, null(), null(), null_mut(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_transcode(null_mut(), whole.0, p, n, null(), &raw mut out, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_transcode(tr.0, null(), p, n, null(), &raw mut out, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(tr.error(), "the codestream is NULL");
        assert_eq!(
            pnj2k_transcode(tr.0, whole.0, null(), n, null(), &raw mut out, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(tr.error().contains("NULL"), "{}", tr.error());
        assert_eq!(
            pnj2k_transcode(tr.0, whole.0, p, n, null(), null_mut(), &raw mut report),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(out.data.is_null());
        assert_eq!(report.layers, 0);
        assert_eq!(
            pnj2k_transcode(tr.0, whole.0, p, n, null(), &raw mut out, null_mut()),
            PNJ2K_OK
        );
        pnj2k_buffer_free(&raw mut out);
        // A prefix's transcode, which keeps a warning.
        assert_eq!(
            pnj2k_transcode(tr.0, cs.0, p, n - 2, null(), &raw mut out, &raw mut report),
            PNJ2K_OK
        );
        pnj2k_buffer_free(&raw mut out);
        assert_eq!(pnj2k_transcoder_warning_count(tr.0), 1);
        assert_eq!(
            pnj2k_transcoder_warning(tr.0, 0, null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_transcoder_warning_count(null()), 0);
        assert_eq!(
            pnj2k_transcoder_warning(null(), 0, &raw mut w),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            CStr::from_ptr(pnj2k_transcoder_last_error(null()))
                .to_str()
                .unwrap(),
            "the transcoder is NULL"
        );
        pnj2k_transcoder_free(null_mut());
        // NULL for an allocator is the system's.
        let t = pnj2k_transcoder_new(null());
        assert!(!t.is_null());
        pnj2k_transcoder_free(t);
    }
}

/// Each entry point of the transcoder's, with a panic raised inside its
/// guard: a transcode returns `PNJ2K_INTERNAL` and keeps the message, its
/// buffer untouched, and the transcoder transcodes afterwards; a
/// constructor returns NULL, a free frees nothing, and the functions that
/// read a field run no guard.
#[test]
fn transcoder_panics_are_caught_at_the_boundary() {
    let data = sample(1);
    let (p, n) = (data.as_ptr(), data.len());
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let tr = Tr::new();
    let mut out = buffer();
    panics!(
        "transcode",
        pnj2k_transcode(tr.0, cs.0, p, n, null(), &raw mut out, null_mut())
    );
    panics!(
        "transcode_data",
        pnj2k_transcode_data(tr.0, p, n, null(), null(), &raw mut out, null_mut())
    );
    let message = tr.error();
    assert!(message.starts_with("internal error"), "{message}");
    assert!(message.contains("the test hook's panic"), "{message}");
    assert!(out.data.is_null());
    panics!(
        "transcoder_warning",
        pnj2k_transcoder_warning(tr.0, 0, &mut warning())
    );
    // The transcoder transcodes again after a panic.
    transcoded(&tr, &cs, &data, null()).unwrap();
    hook::arm();
    // SAFETY: the hook panics inside the guard; no transcoder is made.
    assert!(unsafe { pnj2k_transcoder_new(null()) }.is_null());
    // SAFETY: a transcoder made here and freed once, by the second free:
    // the hook stops the first before it frees.
    unsafe {
        let other = pnj2k_transcoder_new(null());
        hook::arm();
        pnj2k_transcoder_free(other);
        let s = pnj2k_transcode(other, cs.0, p, n, null(), &raw mut out, null_mut());
        assert_eq!(s, PNJ2K_OK);
        pnj2k_buffer_free(&raw mut out);
        pnj2k_transcoder_free(other);
    };
    hook::arm();
    // SAFETY: a live transcoder.
    unsafe {
        let _ = pnj2k_transcoder_last_error(tr.0);
        let _ = pnj2k_transcoder_warning_count(tr.0);
    }
    assert!(
        hook::disarm(),
        "an entry point that reads a field ran a guard"
    );
}

/// Checks that `tr`'s warnings, from its last transcode, are `want`, as the
/// Rust transcoder's report gives them: each of the kind, marker code or
/// box type, offset and tile a decode's warning of it has, and its message.
fn assert_warnings(tr: &Tr, want: &[pnj2k::Warning], what: &str) {
    // SAFETY: a live transcoder.
    let count = unsafe { pnj2k_transcoder_warning_count(tr.0) };
    assert_eq!(count, want.len(), "{what}");
    for (i, w) in want.iter().enumerate() {
        let mut got = warning();
        // SAFETY: a live transcoder and a warning; the message is read
        // before the next call.
        let message = unsafe {
            assert_eq!(pnj2k_transcoder_warning(tr.0, i, &raw mut got), PNJ2K_OK);
            CStr::from_ptr(got.message).to_str().unwrap().to_owned()
        };
        let (kind, code, offset, tile) = crate::decoder::warning_fields(w);
        assert_eq!(
            (got.kind, got.code, got.offset, got.tile),
            (kind as u32, code, offset, tile),
            "{what}, warning {i}"
        );
        assert_eq!(message, w.to_string(), "{what}, warning {i}");
    }
}

/// `data` without the tile-parts of tile `tile`: the main header, then the
/// rest of its tile-parts, walked by their lengths, then what follows.
fn without_tile(data: &[u8], tile: u16) -> Vec<u8> {
    let at_u16 = |at: usize| u16::from_be_bytes([data[at], data[at + 1]]);
    let mut at = 2;
    while at_u16(at) != 0xFF90 {
        at += 2 + usize::from(at_u16(at + 2));
    }
    let mut out = data[..at].to_vec();
    while at_u16(at) == 0xFF90 {
        let psot = u32::from_be_bytes(data[at + 6..at + 10].try_into().unwrap()) as usize;
        if at_u16(at + 4) != tile {
            out.extend_from_slice(&data[at..at + psot]);
        }
        at += psot;
    }
    out.extend_from_slice(&data[at..]);
    out
}

/// `data` with its main header's COD naming the colour transform: SGcod's
/// byte, after the marker, Lcod, Scod, the progression and the layers.
fn with_colour_transform(mut data: Vec<u8>) -> Vec<u8> {
    let cod = data
        .windows(2)
        .position(|m| m == [0xFF, 0x52])
        .expect("a COD marker segment");
    data[cod + 8] = 1;
    data
}

/// What a transcode repaired, carried and warned of reaches C as the Rust
/// transcoder's report gives it, in `repairs`, `PNJ2K_TRANSCODE_CARRIED`
/// and the transcoder's warnings, each with the bytes of the Rust
/// transcode: a colour transform named for one component, repaired; a
/// missing tile, its headers made again; a colour transform over
/// components of other bit depths, carried; an HTJ2K codestream, passed
/// through as it is; a prefix, its truncation warned of; and an undamaged
/// codestream, of none.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn repairs_and_warnings_reach_c_as_the_rust_transcoder_gives_them() {
    use pnj2k::Warning as W;
    use pnj2k::encode::{PlanarImage, PlaneRef};
    use pnj2k::transcode::TranscodeParams;

    let clean = encoded_gradient(64, 48);
    // Four tiles, the third left out.
    let px = gradient(64, 48, false);
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_TILES;
    (c.tile_width, c.tile_height) = (32, 24);
    let mut p = encode_params();
    p.preset = pnj2k_preset::PNJ2K_PRESET_PART1 as u32;
    p.codestream = &raw const c;
    let tiled = encoded(&source(&px, 64, 48, 3), &p).unwrap();
    let missing = without_tile(&tiled, 2);
    // Three components of 8, 8 and 6 bits, which the encoder writes with no
    // colour transform, given one.
    let plane = |k: usize| -> Vec<u8> { px.iter().skip(k).step_by(3).copied().collect() };
    let low: Vec<u8> = plane(2).iter().map(|v| v >> 2).collect();
    let (red, green) = (plane(0), plane(1));
    let comps = [
        PlaneRef::new(&*red, 64, 48, 64),
        PlaneRef::new(&*green, 64, 48, 64),
        PlaneRef::new(&*low, 64, 48, 64).precision(6, false),
    ];
    let depths = pnj2k::Encoder::new(
        pnj2k::EncodeParams::builder()
            .reversible(true)
            .build()
            .unwrap(),
    )
    .encode(&PlanarImage::new(64, 48, &comps))
    .unwrap();
    let depths = with_colour_transform(depths);
    let one = with_colour_transform(sample(1));
    let tr = Tr::new();
    let dec = Dec::new();
    let ht = {
        let cs = Cs::parse(&dec, &clean);
        transcoded(&tr, &cs, &clean, null()).unwrap().0
    };
    let prefix = sample(1)[..sample(1).len() - 2].to_vec();
    let cases: [(&str, &[u8], u32, Option<W>); 6] = [
        (
            "a colour transform of one component",
            &one,
            PNJ2K_TRANSCODE_COLOUR_TRANSFORM,
            Some(W::ColourTransformSkipped { tile: 0 }),
        ),
        (
            "a missing tile",
            &missing,
            PNJ2K_TRANSCODE_MISSING_TILES | PNJ2K_TRANSCODE_HEADERS,
            Some(W::MissingTile { tile: 2 }),
        ),
        (
            "a colour transform over other depths",
            &depths,
            PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH,
            Some(W::ColourTransformDepth { tile: 0 }),
        ),
        (
            "an HTJ2K codestream",
            &ht,
            PNJ2K_TRANSCODE_PASSED_THROUGH,
            None,
        ),
        ("a prefix", &prefix, 0, Some(W::Truncated)),
        ("an undamaged codestream", &clean, 0, None),
    ];
    for (what, data, flags, warned) in cases {
        let cs = Cs::parse(&dec, data);
        let (bytes, report) = transcoded(&tr, &cs, data, null()).unwrap();
        let (want, r) = rust_transcoded(data, pnj2k::Mode::Lenient, TranscodeParams::new())
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(bytes == want, "{what}");
        assert_eq!(report_values(&report), rust_report_values(&r), "{what}");
        assert_eq!(
            report.repairs & flags,
            flags,
            "{what}: {:#x}",
            report.repairs
        );
        assert_eq!(
            report.repairs & PNJ2K_TRANSCODE_CARRIED != 0,
            r.repairs.carried(),
            "{what}"
        );
        assert_warnings(&tr, &r.warnings, what);
        if let Some(w) = &warned {
            assert!(r.warnings.contains(w), "{what}: {:?}", r.warnings);
        }
        if flags & PNJ2K_TRANSCODE_PASSED_THROUGH != 0 {
            assert!(bytes == data, "{what}");
        }
        if flags == 0 && warned.is_none() {
            assert_eq!(report.repairs, 0, "{what}");
        }
    }
}

/// Every flag of `pnj2k::transcode::Repairs`, as `transcoder.rs` declares
/// them, has a `PNJ2K_TRANSCODE_*` constant of its own, of the same bit;
/// the flags are apart; and `PNJ2K_TRANSCODE_CARRIED` holds those
/// `Repairs::carried` counts, and no others. A flag added to `Repairs`
/// fails this until it is given a constant here and in `types.rs`.
#[test]
fn every_repair_has_a_flag_of_its_own() {
    use pnj2k::transcode::Repairs as R;
    let all = [
        ("HEADERS", R::HEADERS, PNJ2K_TRANSCODE_HEADERS),
        (
            "MISSING_TILES",
            R::MISSING_TILES,
            PNJ2K_TRANSCODE_MISSING_TILES,
        ),
        ("PACKETS", R::PACKETS, PNJ2K_TRANSCODE_PACKETS),
        ("CODE_BLOCKS", R::CODE_BLOCKS, PNJ2K_TRANSCODE_CODE_BLOCKS),
        (
            "COLOUR_TRANSFORM",
            R::COLOUR_TRANSFORM,
            PNJ2K_TRANSCODE_COLOUR_TRANSFORM,
        ),
        (
            "COLOUR_TRANSFORM_DEPTH",
            R::COLOUR_TRANSFORM_DEPTH,
            PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH,
        ),
        (
            "PROGRESSION_SAMPLING",
            R::PROGRESSION_SAMPLING,
            PNJ2K_TRANSCODE_PROGRESSION_SAMPLING,
        ),
        (
            "PROGRESSION_VOLUMES",
            R::PROGRESSION_VOLUMES,
            PNJ2K_TRANSCODE_PROGRESSION_VOLUMES,
        ),
        ("BOXES", R::BOXES, PNJ2K_TRANSCODE_BOXES),
        (
            "PASSED_THROUGH",
            R::PASSED_THROUGH,
            PNJ2K_TRANSCODE_PASSED_THROUGH,
        ),
        (
            "BOXES_LEFT_OUT",
            R::BOXES_LEFT_OUT,
            PNJ2K_TRANSCODE_BOXES_LEFT_OUT,
        ),
        (
            "REGION_SHIFT",
            R::REGION_SHIFT,
            PNJ2K_TRANSCODE_REGION_SHIFT,
        ),
        (
            "BACKGROUND_BITS",
            R::BACKGROUND_BITS,
            PNJ2K_TRANSCODE_BACKGROUND_BITS,
        ),
    ];
    let source = include_str!("../../pnj2k/src/transcoder.rs");
    let body = source
        .split_once("impl Repairs {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .expect("transcoder.rs implements Repairs")
        .0;
    let mut declared: Vec<&str> = body
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("pub const "))
        .filter_map(|rest| rest.split_once(':').map(|(name, _)| name))
        .filter(|name| {
            name.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
        .filter(|&name| name != "NONE")
        .collect();
    declared.sort_unstable();
    let mut named: Vec<&str> = all.iter().map(|&(name, _, _)| name).collect();
    named.sort_unstable();
    assert_eq!(named, declared, "a Repairs flag without a C constant here");
    let mut union = 0;
    for (name, rust, c) in all {
        assert_eq!(rust.bits(), c, "{name}");
        assert_eq!(c.count_ones(), 1, "{name}");
        assert_eq!(union & c, 0, "{name}");
        union |= c;
        assert_eq!(c & PNJ2K_TRANSCODE_CARRIED != 0, rust.carried(), "{name}");
    }
    assert_eq!(PNJ2K_TRANSCODE_CARRIED & !union, 0);
}

/// Where the layers end is what the Rust API gives, as many of them as the
/// caller has room for, with how many there are whether or not it has.
#[test]
fn layer_ends_are_the_librarys_as_far_as_there_is_room() {
    let px = gradient(64, 64, false);
    let params = pnj2k::EncodeParams::second_life();
    let data = pnj2k::Encoder::new(params)
        .encode(&pnj2k::ImageRef::new(&px, 64, 64, 64 * 3, 3))
        .unwrap();
    let want = pnj2k::Codestream::parse(&data, pnj2k::Mode::Lenient)
        .unwrap()
        .layer_ends(&data)
        .unwrap();
    assert!(want.len() > 1);
    let dec = Dec::new();
    let cs = Cs::parse(&dec, &data);
    let ask = |data: *const u8, len, ends: *mut u64, capacity, count: *mut usize| {
        // SAFETY: a live decoder and codestream, and what each case says.
        unsafe { pnj2k_codestream_layer_ends(dec.0, cs.0, data, len, ends, capacity, count) }
    };
    let (p, n) = (data.as_ptr(), data.len());
    for capacity in 0..=want.len() + 2 {
        let mut ends = vec![u64::MAX; want.len() + 2];
        let mut count = usize::MAX;
        let s = ask(p, n, ends.as_mut_ptr(), capacity, &raw mut count);
        assert_eq!((s, count), (PNJ2K_OK, want.len()), "{}", dec.error());
        let held = capacity.min(want.len());
        assert_eq!(ends[..held], want[..held]);
        assert!(ends[held..].iter().all(|&e| e == u64::MAX), "{ends:?}");
    }
    let mut count = usize::MAX;
    assert_eq!(ask(p, n, null_mut(), 0, &raw mut count), PNJ2K_OK);
    assert_eq!(count, want.len());

    // Refused, and nothing written.
    let mut count = usize::MAX;
    for (s, want) in [
        (
            ask(p, n, null_mut(), 1, &raw mut count),
            PNJ2K_INVALID_ARGUMENT,
        ),
        (ask(p, n, null_mut(), 0, null_mut()), PNJ2K_INVALID_ARGUMENT),
        (
            ask(null(), n, null_mut(), 0, &raw mut count),
            PNJ2K_INVALID_ARGUMENT,
        ),
        (
            ask(p, 4, null_mut(), 0, &raw mut count),
            PNJ2K_DATA_MISMATCH,
        ),
    ] {
        assert_eq!((s, count), (want, usize::MAX), "{}", dec.error());
    }
}

/// A transcode from a file's bytes gives what parsing them and transcoding
/// the codestream gives, under a parse's mode and limits, with the failure
/// of either on the transcoder.
#[test]
fn a_transcode_of_data_is_a_parse_and_a_transcode() {
    let data = sample(3);
    let cut = &data[..data.len() - 6];
    let dec = Dec::new();
    let tr = Tr::new();
    let run = |data: &[u8], parse: *const pnj2k_parse_params| {
        let mut buf = buffer();
        let mut report = transcode_report();
        // SAFETY: a live transcoder, the data, parse parameters NULL or
        // valid, and a buffer and a report.
        let s = unsafe {
            pnj2k_transcode_data(
                tr.0,
                data.as_ptr(),
                data.len(),
                parse,
                null(),
                &raw mut buf,
                &raw mut report,
            )
        };
        if s != PNJ2K_OK {
            assert!(buf.data.is_null(), "a failed transcode filled its buffer");
            return Err((s, tr.error()));
        }
        let bytes = contents(&buf);
        // SAFETY: the buffer the transcode filled, freed once.
        unsafe { pnj2k_buffer_free(&raw mut buf) };
        Ok((bytes, report.repairs, report.layers))
    };
    let whole = Cs::parse(&dec, &data);
    let (want, report) = transcoded(&tr, &whole, &data, null()).unwrap();
    assert_eq!(
        run(&data, null()).unwrap(),
        (want, report.repairs, report.layers)
    );

    // What is no file at all, then limits and strict mode, refuse it.
    let (s, message) = run(b"not a file", null()).unwrap_err();
    assert_eq!(s, PNJ2K_NOT_JPEG2000, "{message}");
    assert_ne!(message, "");
    // SAFETY: integers, for which zeros are values.
    let mut parse: pnj2k_parse_params = unsafe { std::mem::zeroed() };
    parse.struct_size = size_of::<pnj2k_parse_params>();
    parse.max_width = 1;
    assert_eq!(
        run(&data, &raw const parse).unwrap_err().0,
        PNJ2K_LIMIT_EXCEEDED
    );
    parse.max_width = 0;
    parse.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
    assert_eq!(run(cut, &raw const parse).unwrap_err().0, PNJ2K_STRICT);

    // A buffer still holding bytes is refused before anything is parsed.
    let mut buf = buffer();
    let mut again = || {
        // SAFETY: a live transcoder, data that is no file but readable, and
        // a buffer.
        unsafe {
            pnj2k_transcode_data(
                tr.0,
                data.as_ptr(),
                data.len(),
                null(),
                null(),
                &raw mut buf,
                null_mut(),
            )
        }
    };
    assert_eq!(again(), PNJ2K_OK);
    assert_eq!(again(), PNJ2K_INVALID_ARGUMENT);
    // SAFETY: the buffer the first filled, freed once.
    unsafe { pnj2k_buffer_free(&raw mut buf) };
}

/// The weighting's strength, alpha's weight and the dropping of an opaque
/// alpha reach the encoder where their bits name them, and only there.
#[test]
#[cfg_attr(miri, ignore = "minutes under Miri")]
fn the_weights_and_an_opaque_alpha_reach_the_encoder() {
    use pnj2k::encode::EncodeParamsBuilder as B;
    /// What is set, the pixels, its bit, and how C and Rust set it.
    type Case<'a> = (
        &'static str,
        &'a [u8],
        u64,
        fn(&mut pnj2k_codestream_params),
        fn(B) -> B,
    );
    let (w, h) = (64u32, 64u32);
    // Opaque, then not.
    let opaque: Vec<u8> = gradient(w, h, true)
        .chunks(4)
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    let varied = gradient(w, h, true);
    let cases: [Case<'_>; 4] = [
        (
            "nothing",
            &varied,
            0,
            |c| (c.weighting_strength, c.alpha_weight) = (9.0, 9.0),
            |b| b,
        ),
        (
            "the strength",
            &varied,
            PNJ2K_CS_WEIGHTING_STRENGTH,
            |c| c.weighting_strength = 1.0,
            |b| b.weighting_strength(1.0),
        ),
        (
            "alpha's weight",
            &varied,
            PNJ2K_CS_ALPHA_WEIGHT,
            |c| c.alpha_weight = 8.0,
            |b| b.alpha_weight(8.0),
        ),
        (
            "an opaque alpha kept",
            &opaque,
            PNJ2K_CS_DROP_OPAQUE_ALPHA,
            |c| c.drop_opaque_alpha = 0,
            |b| b.drop_opaque_alpha(false),
        ),
    ];
    for (what, px, fields, set, rust) in cases {
        let mut c = codestream_params();
        c.fields = fields;
        set(&mut c);
        let mut p = encode_params();
        p.preset = pnj2k_preset::PNJ2K_PRESET_SECOND_LIFE as u32;
        let preset = encoded(&source(px, w, h, 4), &p).unwrap();
        p.codestream = &raw const c;
        let got = encoded(&source(px, w, h, 4), &p).unwrap();
        let params = rust(pnj2k::EncodeParams::second_life().into_builder())
            .build()
            .unwrap();
        let want = pnj2k::Encoder::new(params)
            .encode(&pnj2k::ImageRef::new(px, w, h, w as usize * 4, 4))
            .unwrap();
        assert!(got == want, "{what}");
        assert_eq!(got == preset, fields == 0, "{what}");
    }
    // Out of their ranges, they are refused by name.
    let mut c = codestream_params();
    c.fields = PNJ2K_CS_ALPHA_WEIGHT;
    let mut p = encode_params();
    p.codestream = &raw const c;
    let (s, message) = encoded(&source(&varied, w, h, 4), &p).unwrap_err();
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{message}");
    assert!(message.contains("alpha weight"), "{message}");
}
