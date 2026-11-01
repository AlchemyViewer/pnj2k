//! Every entry point, called as C calls it: good arguments, NULL pointers,
//! wrong struct sizes, short buffers, and panics caught at the boundary.

use std::ffi::{CStr, c_void};
use std::ptr::{self, null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::*;

/// A switch that makes the next entry point on this thread panic inside
/// its guard.
pub(crate) mod hook {
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn arm() {
        ARMED.set(true);
    }

    pub(crate) fn fire() {
        if ARMED.replace(false) {
            panic!("the test hook's panic");
        }
    }
}

/// A tiny codestream, an 8x8 mid-grey image with `components` components:
/// empty packets, one layer, one level.
fn sample(components: u16) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let siz_len = 38 + 3 * components;
    b.extend_from_slice(&[0xFF, 0x51]);
    b.extend_from_slice(&siz_len.to_be_bytes());
    b.extend_from_slice(&[0, 0]);
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&components.to_be_bytes());
    for _ in 0..components {
        b.extend_from_slice(&[7, 1, 1]);
    }
    b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
    b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3]);
    // A comment: "pnj2k", registered as text.
    b.extend_from_slice(&[0xFF, 0x64, 0, 9, 0, 1]);
    b.extend_from_slice(b"pnj2k");
    let packets = 2 * usize::from(components);
    let psot = (14 + packets) as u32;
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&psot.to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend(std::iter::repeat_n(0, packets));
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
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
        reserved: 0,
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
        let s =
            unsafe { pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), null(), &mut cs) };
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
fn abi_version_is_the_constant() {
    assert_eq!(pnj2k_abi_version(), PNJ2K_ABI_VERSION);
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
fn every_status_has_a_message() {
    for s in 0..=PNJ2K_INTERNAL {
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
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &mut i) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!((i.width, i.height, i.components, i.precision), (8, 8, 3, 8));
    assert_eq!((i.levels, i.max_reduce, i.layers), (1, 1, 1));
    assert_eq!(
        i.progression,
        pnj2k_progression::PNJ2K_PROGRESSION_LRCP as u32
    );
    assert!(i.reversible && !i.is_signed && !i.jp2);
    assert_eq!(i.struct_size, size_of::<pnj2k_info>());
}

#[test]
fn probe_refuses_bad_arguments_and_data() {
    let data = sample(1);
    let mut i = info();
    // SAFETY: each call passes a NULL or a valid pointer.
    unsafe {
        assert_eq!(pnj2k_probe(null(), 4, &mut i), PNJ2K_INVALID_ARGUMENT);
        assert_eq!(
            pnj2k_probe(data.as_ptr(), data.len(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_probe(null(), 0, &mut i), PNJ2K_TRUNCATED);
        assert_eq!(
            pnj2k_probe(b"GIF89a".as_ptr(), 6, &mut i),
            PNJ2K_NOT_JPEG2000
        );
        assert_eq!(pnj2k_probe(data.as_ptr(), 20, &mut i), PNJ2K_TRUNCATED);
        let mut empty = data.clone();
        empty[8..12].fill(0);
        assert_eq!(
            pnj2k_probe(empty.as_ptr(), empty.len(), &mut i),
            PNJ2K_INVALID_DATA
        );
        assert_eq!(pnj2k_probe(data.as_ptr(), 2, &mut i), PNJ2K_TRUNCATED);
    }
}

#[test]
fn struct_sizes_are_checked() {
    let data = sample(1);
    let mut i = info();
    i.struct_size = 8;
    // SAFETY: the struct holds more than the size it claims.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &mut i) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    i.struct_size = 1 << 20;
    // SAFETY: as above; the size is refused before anything past it is read.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &mut i) };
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
    // SAFETY: the struct holds the size it claims.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &raw mut n.info) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!((n.info.width, n.later), (8, [0, 0]));
    assert_eq!(n.info.struct_size, size_of::<Newer>());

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
    // SAFETY: valid decoder, data, params and image.
    let s = unsafe {
        pnj2k_decode(
            dec.0,
            data.as_ptr(),
            data.len(),
            &raw const p.params,
            &mut img,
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
            &raw const p.params,
            &mut img,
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
    layout!(pnj2k_decode_params, size 72, min 72, {
        struct_size: 0, parse: 8, cancel: 16, reduce: 24, first_component: 28,
        component_count: 32, format: 36, flags: 40, layers: 44, region_x: 48, region_y: 52,
        region_width: 56, region_height: 60, threads: 64, reserved: 68,
    });
    layout!(pnj2k_info, size 80, min 80, {
        struct_size: 0, width: 8, height: 12, x_offset: 16, y_offset: 20, components: 24,
        precision: 28, tile_width: 32, tile_height: 36, tiles: 40, levels: 44, max_reduce: 48,
        layers: 52, progression: 56, code_block_width: 60, code_block_height: 64, profile: 68,
        is_signed: 72, subsampled: 73, reversible: 74, colour_transform: 75, jp2: 76,
        reserved: 77,
    });
    layout!(pnj2k_image, size 72, min 72, {
        struct_size: 0, pixels: 8, size: 16, stride: 24, width: 32, height: 36, format: 40,
        reserved: 44, release: 48, release_user: 56, capacity: 64,
    });
    layout!(pnj2k_reach, size 80, min 80, {
        struct_size: 0, levels: 8, complete: 12, reserved: 13, layers: 14,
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
    layout!(pnj2k_encode_params, size 48, min 48, {
        struct_size: 0, comment: 8, flags: 16, content: 20, weighting: 24,
        pixels_per_degree: 28, resize_width: 32, resize_height: 36, rate: 40, quality_cap: 44,
    });
    layout!(pnj2k_source, size 48, min 48, {
        struct_size: 0, pixels: 8, size: 16, stride: 24, width: 32, height: 36, channels: 40,
        reserved: 44,
    });
    layout!(pnj2k_buffer, size 48, min 48, {
        struct_size: 0, data: 8, len: 16, capacity: 24, release: 32, release_user: 40,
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
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    // The decode parameters' last four bytes.
    let mut dp = params();
    dp.reserved = 1;
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    // SAFETY: valid decoder, data, params and image.
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &dp, &mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(dec.error().contains("reserved"), "{}", dec.error());
    // The source's last four bytes.
    let px = [0u8; 64];
    let mut src = source(&px, 8, 8, 1);
    // SAFETY: bytes 44 to 48 of a 48-byte struct.
    unsafe { poke(&mut src, 44, 1) };
    let enc = Enc::new();
    let mut out = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &src, null(), &mut out) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
    assert!(enc.error().contains("reserved"), "{}", enc.error());

    // Filled structs have their reserved bytes written zero.
    let mut i = info();
    // SAFETY: bytes 76 to 80 of an 80-byte struct; byte 76 is `jp2`,
    // which the probe writes.
    unsafe { poke(&mut i, 76, 0xAAAA_AA00) };
    // SAFETY: valid data and info.
    let s = unsafe { pnj2k_probe(data.as_ptr(), data.len(), &mut i) };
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
        let d = pnj2k_decoder_new(&a);
        assert!(!d.is_null());
        pnj2k_decoder_free(d);
        a.deallocate = None;
        assert!(pnj2k_decoder_new(&a).is_null());
        a = allocator(&c);
        a.struct_size = 4;
        assert!(pnj2k_decoder_new(&a).is_null());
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
    let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img) };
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
    let s =
        unsafe { pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), &p, &mut img) };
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
    let s =
        unsafe { pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), &p, &mut img) };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert!(wide.iter().all(|&v| v == 128 * 257));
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_BUFFER_TOO_SMALL);
        assert!(dec.error().contains("63"), "{}", dec.error());
        let mut img = image(&mut buf);
        img.stride = 7;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_BUFFER_TOO_SMALL);
        let mut p = params();
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY16 as u32;
        let mut img = image(&mut buf);
        img.stride = 17;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        let mut img = image(&mut buf[1..]);
        img.stride = 16;
        img.size = 63;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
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
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &p, &mut info);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((info.width, info.height, info.size), (3, 4, 36));
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    }
    assert_eq!((img.width, img.height, img.stride), (3, 4, 9));
    assert!(buf[..36].iter().all(|&v| v == 128));
    let call = |p: &pnj2k_decode_params| {
        let mut buf = [0u8; 256];
        let mut img = image(&mut buf);
        // SAFETY: valid decoder, data, params and image.
        unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), p, &mut img) }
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
        unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), p, &mut img) }
    };
    let mut p = params();
    p.flags = 32;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_ARGUMENT);
    p = params();
    p.format = 9;
    assert_eq!(call(&p, &mut buf), PNJ2K_INVALID_ARGUMENT);
    p = params();
    p.format = pnj2k_pixel_format::PNJ2K_FORMAT_RGBA8 as u32;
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
    let mut img = image(&mut copy[..]);
    // SAFETY: the decode refuses before it writes.
    let s = unsafe { pnj2k_decode(dec.0, copy.as_ptr(), data.len(), null(), &mut img) };
    assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
}

#[test]
fn null_pointers_are_refused() {
    let data = sample(1);
    let dec = Dec::new();
    let mut buf = [0u8; 64];
    let mut img = image(&mut buf);
    let mut cs = null_mut();
    let mut planes = null_mut();
    let mut r = reach();
    // SAFETY: every call passes NULL where it is checked.
    unsafe {
        assert_eq!(
            pnj2k_decode(null_mut(), data.as_ptr(), data.len(), null(), &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_decode(dec.0, null(), 10, null(), &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert!(dec.error().contains("NULL"), "{}", dec.error());
        assert_eq!(
            pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_parse(null_mut(), data.as_ptr(), data.len(), null(), &mut cs),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_decode(dec.0, null(), data.as_ptr(), data.len(), null(), &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_decode_planes(
                dec.0,
                null(),
                data.as_ptr(),
                data.len(),
                null(),
                &mut planes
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
            pnj2k_codestream_reach(dec.0, null(), data.as_ptr(), data.len(), &mut r),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_extend(dec.0, null_mut(), data.as_ptr(), data.len()),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_codestream_image_info(dec.0, null(), null(), &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_codestream_comment_count(null()), 0);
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
        assert_eq!(pnj2k_decoder_reach(null(), &mut r), PNJ2K_INVALID_ARGUMENT);
        assert!(!pnj2k_decoder_last_error(null()).is_null());
        pnj2k_image_free(null_mut());
        pnj2k_planes_free(null_mut());
        pnj2k_codestream_free(null_mut());
        pnj2k_cancel_free(null_mut());
        pnj2k_cancel_raise(null());
        pnj2k_cancel_reset(null());
        assert!(!pnj2k_cancel_is_raised(null()));
    }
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
        let s = pnj2k_codestream_parse(null_mut(), data.as_ptr(), data.len(), null(), &mut cs);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(cs.is_null());
        let s = pnj2k_decode_planes(null_mut(), data.as_ptr(), data.len(), null(), &mut planes);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(planes.is_null());
        planes = dangling.cast();
        let s = pnj2k_codestream_decode_planes(
            null_mut(),
            parsed_cs.0,
            data.as_ptr(),
            data.len(),
            null(),
            &mut planes,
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert!(!img.pixels.is_null() && img.release.is_some());
        assert_eq!((img.size, img.stride), (8 * 8 * 3, 24));
        assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGB8 as u32);
        let pixels = std::slice::from_raw_parts(img.pixels, img.size);
        assert!(pixels.iter().all(|&v| v == 128));
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        drop(dec);
        // The image outlives its decoder.
        pnj2k_image_free(&mut img);
        assert!(img.pixels.is_null() && img.release.is_none());
        assert_eq!(c.frees.load(Ordering::Relaxed), 1);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        pnj2k_image_free(&mut img);
        assert_eq!(c.frees.load(Ordering::Relaxed), 1);
    }

    // The system allocator's images free the same way; the caller's own
    // buffer is left alone.
    let dec = Dec::new();
    let mut img = owned_image();
    let mut buf = [0u8; 64];
    let mut mine = image(&mut buf);
    // SAFETY: as above.
    unsafe {
        assert_eq!(
            pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img),
            PNJ2K_OK
        );
        pnj2k_image_free(&mut img);
        assert!(img.pixels.is_null());
        let one = sample(1);
        assert_eq!(
            pnj2k_decode(dec.0, one.as_ptr(), one.len(), null(), &mut mine),
            PNJ2K_OK
        );
        pnj2k_image_free(&mut mine);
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let cs = Cs::parse(&dec, &data);
        let mut img = owned_image();
        let s = pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let (pixels, release) = (img.pixels, img.release);
        let mut p = params();
        p.reduce = 1;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &p, &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!((img.width, img.height, img.size), (4, 4, 3 * 8 + 4));
        assert_eq!((img.pixels, img.release), (pixels, release));
        pnj2k_image_free(&mut img);
        assert!(img.pixels.is_null() && img.release.is_none());
    }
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let before = img;
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(dec.error().contains("pnj2k_image_free"), "{}", dec.error());
        assert_eq!((img.pixels, img.release), (before.pixels, before.release));
        let s = pnj2k_resize(enc.0, &source(&px, 8, 8, 1), 4, 4, 0, &mut img);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(enc.error().contains("pnj2k_image_free"), "{}", enc.error());
        pnj2k_image_free(&mut img);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        // Freed, it is filled again.
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        pnj2k_image_free(&mut img);
    }
    assert_eq!(*c.mismatches.lock().unwrap(), []);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
        assert!(img.pixels.is_null());
        let mut planes = null_mut();
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &mut planes);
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let mut img = owned_image();
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_CANCELLED);
        assert!(img.pixels.is_null());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        assert_eq!(c.live.load(Ordering::Relaxed), 0);
        pnj2k_cancel_free(token);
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_CANCELLED);
        assert_eq!(dec.error(), "cancelled");
        pnj2k_cancel_reset(token);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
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
        assert_eq!(pnj2k_codestream_info(cs.0, &mut i), PNJ2K_OK);
        assert_eq!((i.width, i.components, i.max_reduce), (8, 3, 1));
        assert_eq!(pnj2k_codestream_component(cs.0, 2, &mut comp), PNJ2K_OK);
        assert_eq!(
            (comp.precision, comp.dx, comp.dy, comp.is_signed),
            (8, 1, 1, false)
        );
        assert_eq!(
            pnj2k_codestream_component(cs.0, 3, &mut comp),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(pnj2k_codestream_comment_count(cs.0), 1);
        assert_eq!(pnj2k_codestream_comment(cs.0, 0, &mut com), PNJ2K_OK);
        assert_eq!(std::slice::from_raw_parts(com.data, com.len), b"pnj2k");
        assert_eq!(com.registration, 1);
        assert_eq!(
            pnj2k_codestream_comment(cs.0, 1, &mut com),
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
        let s = pnj2k_codestream_parse(dec.0, cut.as_ptr(), cut.len(), &pp, &mut cs);
        assert_eq!(s, PNJ2K_STRICT, "{}", dec.error());
        assert!(cs.is_null());
        pp.mode = 7;
        let s = pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &pp, &mut cs);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        pp = parse_params();
        pp.max_width = 4;
        let s = pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &pp, &mut cs);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        pp = parse_params();
        pp.max_decoded_bytes = 1;
        let mut p = params();
        p.parse = &pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        // The layout limit holds a codestream's reach and decodes.
        pp = parse_params();
        pp.max_layout_bytes = 1;
        let s = pnj2k_codestream_parse(dec.0, data.as_ptr(), data.len(), &pp, &mut cs);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let mut r = reach();
        let s = pnj2k_codestream_reach(dec.0, cs, data.as_ptr(), data.len(), &mut r);
        assert_eq!(s, PNJ2K_LIMIT_EXCEEDED);
        let s = pnj2k_codestream_decode(dec.0, cs, data.as_ptr(), data.len(), null(), &mut img);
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
        p.parse = &pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        let mut w = warning();
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_TOO_MANY_VOLUMES;
        assert_eq!((w.kind, w.tile), (kind as u32, 0));
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        p.parse = &pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_STRICT);
        pp.max_progression_volumes = 0;
        p.parse = &pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, poc.as_ptr(), poc.len(), &p, &mut img);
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
        let s = pnj2k_decode(dec.0, cut.as_ptr(), cut.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        assert_eq!(w.kind, pnj2k_warning_kind::PNJ2K_WARNING_TRUNCATED as u32);
        let message = CStr::from_ptr(w.message).to_str().unwrap();
        assert!(message.contains("ends"), "{message}");
        assert_eq!(
            pnj2k_decoder_warning(dec.0, 1, &mut w),
            PNJ2K_INVALID_ARGUMENT
        );
        // Bytes after EOC, at the offset where EOC ends.
        let mut longer = data.clone();
        longer.push(0);
        let s = pnj2k_decode(dec.0, longer.as_ptr(), longer.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        assert_eq!(
            w.kind,
            pnj2k_warning_kind::PNJ2K_WARNING_TRAILING_DATA as u32
        );
        assert_eq!(w.offset, data.len() as u64);
        // A clean decode clears them.
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_PROFILE_RESTRICTION;
        assert_eq!(w.kind, kind as u32);
        let message = CStr::from_ptr(w.message).to_str().unwrap();
        assert!(message.contains("code-block style"), "{message}");
        pp.mode = pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        let mut p = params();
        p.parse = &pp;
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        assert_eq!(w.kind, pnj2k_warning_kind::PNJ2K_WARNING_MISSING_BOX as u32);
        assert_eq!(w.code, u32::from_be_bytes(*b"ftyp"));
        // A second header box, ignored where it lies.
        let ftyp = b"jp2 \0\0\0\0jp2 ";
        let data = jp2_file(
            &[(b"ftyp", ftyp), (b"jp2h", &jp2h), (b"jp2h", &jp2h)],
            &sample(1),
        );
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_OK);
        // Mid-grey through the curve: (128 / 255)^1.8, sRGB-encoded.
        assert!(buf.iter().all(|&v| v == 146), "{buf:?}");
        let mut img = image(&mut buf);
        let plain = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(plain, PNJ2K_OK);
        assert!(buf.iter().all(|&v| v == 128));
        p.component_count = 1;
        let mut img = image(&mut buf);
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img);
        assert_eq!(s, PNJ2K_INVALID_REQUEST);
        p.component_count = 0;
        let mut planes = null_mut();
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), &p, &mut planes);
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
        let s = pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_decoder_warning_count(dec.0), 1);
        assert_eq!(pnj2k_decoder_warning(dec.0, 0, &mut w), PNJ2K_OK);
        let kind = pnj2k_warning_kind::PNJ2K_WARNING_INVALID_BOX;
        assert_eq!(w.kind, kind as u32);
        assert_eq!(w.code, u32::from_be_bytes(*b"ihdr"));
        assert_eq!(w.offset, 12 + 20 + 8);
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
        assert_eq!(pnj2k_decoder_reach(dec.0, &mut r), PNJ2K_INVALID_ARGUMENT);
        let cs = Cs::parse(&dec, cut);
        let s = pnj2k_codestream_reach(dec.0, cs.0, cut.as_ptr(), cut.len(), &mut r);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(
            (r.levels, r.complete, r.layers[0], r.layers[1]),
            (2, false, 0, 1)
        );
        let mut buf = [0u8; 64];
        let mut img = image(&mut buf);
        let s = pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), data.len(), null(), &mut img);
        assert_eq!(s, PNJ2K_OK);
        let mut after = reach();
        assert_eq!(pnj2k_decoder_reach(dec.0, &mut after), PNJ2K_OK);
        assert_eq!(
            (after.levels, after.complete, after.layers[0]),
            (2, true, 1)
        );
        // A failure forgets it.
        let s = pnj2k_codestream_decode(dec.0, cs.0, data.as_ptr(), 4, null(), &mut img);
        assert_eq!(s, PNJ2K_DATA_MISMATCH);
        assert_eq!(
            pnj2k_decoder_reach(dec.0, &mut after),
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
        let s = pnj2k_codestream_reach(dec.0, cs.0, data.as_ptr(), data.len(), &mut r);
        assert_eq!(s, PNJ2K_OK);
        assert!(r.complete);
        let s = pnj2k_codestream_extend(dec.0, cs.0, short.as_ptr(), short.len());
        assert_eq!(s, PNJ2K_DATA_MISMATCH);
        // Still the codestream it was.
        let s = pnj2k_codestream_reach(dec.0, cs.0, data.as_ptr(), data.len(), &mut r);
        assert_eq!(s, PNJ2K_OK);
        assert!(r.complete);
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
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &p, &mut img);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(
            (img.width, img.height, img.stride, img.size),
            (4, 4, 24, 96)
        );
        assert_eq!(img.format, pnj2k_pixel_format::PNJ2K_FORMAT_RGB16 as u32);
        assert!(img.pixels.is_null());
        img.stride = 32;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &p, &mut img);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!((img.stride, img.size), (32, 3 * 32 + 24));
        p.format = pnj2k_pixel_format::PNJ2K_FORMAT_GRAY8 as u32;
        let s = pnj2k_codestream_image_info(dec.0, cs.0, &p, &mut img);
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
        let s =
            pnj2k_codestream_decode_planes(dec.0, cs.0, data.as_ptr(), data.len(), &p, &mut planes);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(pnj2k_planes_count(planes), 2);
        assert_eq!(pnj2k_planes_get(planes, 1, &mut pl), PNJ2K_OK);
        assert_eq!(
            (pl.width, pl.height, pl.stride, pl.precision),
            (8, 8, 32, 8)
        );
        assert_eq!(pl.sample_type, pnj2k_sample_type::PNJ2K_SAMPLES_I32 as u32);
        let s = std::slice::from_raw_parts(pl.samples.cast::<i32>(), 64);
        assert!(s.iter().all(|&v| v == 128));
        assert_eq!(pnj2k_planes_get(planes, 2, &mut pl), PNJ2K_INVALID_ARGUMENT);
        pnj2k_planes_free(planes);

        p.flags = PNJ2K_FLOAT_PLANES;
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), &p, &mut planes);
        assert_eq!(s, PNJ2K_OK);
        assert_eq!(pnj2k_planes_get(planes, 0, &mut pl), PNJ2K_OK);
        assert_eq!(pl.sample_type, pnj2k_sample_type::PNJ2K_SAMPLES_F32 as u32);
        assert_eq!(*pl.samples.cast::<f32>(), 128.0);
        pnj2k_planes_free(planes);
    }
}

/// What the header's thread rules rest on: decoders, encoders, planes and
/// tokens move between threads, and codestreams and planes are shared.
#[test]
fn handles_are_send_and_shared_ones_sync() {
    fn send<T: Send>() {}
    fn sync<T: Sync>() {}
    send::<pnj2k::Decoder>();
    send::<pnj2k::Encoder>();
    send::<pnj2k::Planes>();
    sync::<pnj2k::Planes>();
    send::<pnj2k::Codestream>();
    sync::<pnj2k::Codestream>();
    send::<pnj2k_cancel>();
    sync::<pnj2k_cancel>();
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
                            &mut img,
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &mut planes);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    }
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &mut planes);
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 3);
        assert_eq!(c.live.load(Ordering::Relaxed), 3 * 64 * 4);
        drop(dec);
        assert_eq!(pnj2k_planes_get(planes, 2, &mut pl), PNJ2K_OK);
        assert_eq!(*pl.samples.cast::<i32>(), 128);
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
        pnj2k_codestream_decode(dec.0, cs.0, other.as_ptr(), other.len(), null(), &mut img)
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

/// Each entry point that can fail, with a panic raised inside its guard:
/// it returns `PNJ2K_INTERNAL`, keeps the message where it takes a decoder,
/// and the decoder works afterwards.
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
        "decode",
        pnj2k_decode(d, p, n, null(), &mut image(&mut buf))
    );
    panics!(
        "decode_planes",
        pnj2k_decode_planes(d, p, n, null(), &mut planes)
    );
    panics!(
        "parse",
        pnj2k_codestream_parse(d, p, n, null(), &mut out_cs)
    );
    panics!("extend", pnj2k_codestream_extend(d, c, p, n));
    panics!("info", pnj2k_codestream_info(c, &mut info()));
    panics!("component", pnj2k_codestream_component(c, 0, &mut comp));
    panics!("comment", pnj2k_codestream_comment(c, 0, &mut com));
    panics!("reach", pnj2k_codestream_reach(d, c, p, n, &mut reach()));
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
        pnj2k_codestream_decode_planes(d, c, p, n, null(), &mut planes)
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
    let s = unsafe { pnj2k_decode(d, p, n, null(), &mut img) };
    assert_eq!(s, PNJ2K_OK);
    assert!(buf[..192].iter().all(|&v| v == 128));

    // Entry points with no status return their failure value, or nothing.
    hook::arm();
    // SAFETY: NULL asks for the system allocator.
    assert!(unsafe { pnj2k_decoder_new(null()) }.is_null());
    hook::arm();
    assert!(pnj2k_cancel_new().is_null());
    hook::arm();
    // SAFETY: NULL is ignored; the hook panics first anyway.
    unsafe { pnj2k_image_free(&mut owned_image()) };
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
        let dec = Dec(pnj2k_decoder_new(&a));
        let s = pnj2k_decode_planes(dec.0, data.as_ptr(), data.len(), null(), &mut planes);
        assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
        assert!(planes.is_null());
    }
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
        reserved: 0,
    }
}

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
fn threads_decode_as_the_callers_thread_does() {
    let (w, h) = (300u32, 200u32);
    let px = gradient(w, h, false);
    let enc = Enc::new();
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), null(), &mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    let dec = Dec::new();
    let decode = |threads: u32, reduce: u32| {
        let mut p = params();
        (p.threads, p.reduce) = (threads, reduce);
        let mut out = vec![0u8; (w * h * 3) as usize];
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s = unsafe { pnj2k_decode(dec.0, bytes.as_ptr(), bytes.len(), &p, &mut img) };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        let mut planes = null_mut();
        // SAFETY: valid decoder, data, params and out pointer.
        let s = unsafe { pnj2k_decode_planes(dec.0, bytes.as_ptr(), bytes.len(), &p, &mut planes) };
        assert_eq!(s, PNJ2K_OK, "{}", dec.error());
        // SAFETY: planes from the decode, freed once.
        let first = unsafe {
            let mut plane = plane();
            pnj2k_planes_get(planes, 0, &mut plane);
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
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), &p, &mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    assert!(enc.error().is_empty());
    let bytes = contents(&buf);
    let mut out = vec![0u8; (w * h * 3) as usize];
    let mut img = image(&mut out);
    // SAFETY: valid decoder, data and image.
    let s = unsafe { pnj2k_decode(dec.0, bytes.as_ptr(), bytes.len(), null(), &mut img) };
    assert_eq!(s, PNJ2K_OK, "{}", dec.error());
    assert_eq!((img.width, img.height), (w, h));
    assert_eq!(out, px, "lossless");
    let cs = Cs::parse(&dec, &bytes);
    let mut com = comment();
    // SAFETY: valid codestream and comment.
    let s = unsafe { pnj2k_codestream_comment(cs.0, 0, &mut com) };
    assert_eq!(s, PNJ2K_OK);
    // SAFETY: the comment's bytes live as long as the codestream.
    let text = unsafe { std::slice::from_raw_parts(com.data, com.len) };
    assert_eq!(text, b"made by the C API");
    // SAFETY: the buffer an encode filled, freed once; freeing again does
    // nothing.
    unsafe {
        pnj2k_buffer_free(&mut buf);
        assert!(buf.data.is_null() && buf.release.is_none());
        pnj2k_buffer_free(&mut buf);
        pnj2k_buffer_free(null_mut());
    }
}

/// A comment is UTF-8 text, written in Latin-9 as its registration says:
/// text Latin-9 cannot hold is an invalid request, and bytes that are not
/// UTF-8 an invalid argument.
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
        unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 3), &p, buf) }
    };
    let mut buf = buffer();
    let s = encode(c"caf\xC3\xA9 5 \xE2\x82\xAC", &mut buf);
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let cs = Cs::parse(&dec, &contents(&buf));
    let mut com = comment();
    // SAFETY: valid codestream and comment.
    let s = unsafe { pnj2k_codestream_comment(cs.0, 0, &mut com) };
    assert_eq!(s, PNJ2K_OK);
    // SAFETY: the comment's bytes live as long as the codestream.
    let text = unsafe { std::slice::from_raw_parts(com.data, com.len) };
    assert_eq!((com.registration, text), (1, &b"caf\xE9 5 \xA4"[..]));
    // SAFETY: the buffer an encode filled.
    unsafe { pnj2k_buffer_free(&mut buf) };
    assert_eq!(encode(c"\xE6\x97\xA5", &mut buf), PNJ2K_INVALID_REQUEST);
    assert!(enc.error().contains("8859-15"), "{}", enc.error());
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
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, w, h, 4), &p, &mut buf) };
    assert_eq!(s, PNJ2K_OK, "{}", enc.error());
    let bytes = contents(&buf);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&mut buf) };
    let cs = Cs::parse(&dec, &bytes);
    let mut i = info();
    // SAFETY: valid codestream and info.
    assert_eq!(unsafe { pnj2k_codestream_info(cs.0, &mut i) }, PNJ2K_OK);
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
            pnj2k_encode(null_mut(), &src, null(), &mut buf),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_encode(enc.0, null(), null(), &mut buf),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_encode(enc.0, &src, null(), null_mut()),
            PNJ2K_INVALID_ARGUMENT
        );
    }
    assert!(!enc.error().is_empty());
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
        assert_eq!(call(&src, &p, &mut buf), PNJ2K_INVALID_ARGUMENT, "{what}");
    }
    // A buffer too short for the image, no pixels, a stride too short.
    let short = pnj2k_source { size: 10, ..src };
    assert_eq!(call(&short, null(), &mut buf), PNJ2K_INVALID_REQUEST);
    let null_pixels = pnj2k_source {
        pixels: null(),
        ..src
    };
    assert_eq!(call(&null_pixels, null(), &mut buf), PNJ2K_INVALID_ARGUMENT);
    let narrow = pnj2k_source { stride: 5, ..src };
    assert_eq!(call(&narrow, null(), &mut buf), PNJ2K_INVALID_REQUEST);
    assert!(buf.data.is_null());
}

/// Encode flags and decode flags share no bit, and each call refuses the
/// other's: a decode flag handed to an encode is not taken for an encode
/// flag of the same value.
#[test]
fn encode_and_decode_flags_are_apart() {
    let decode =
        PNJ2K_FLIP_ROWS | PNJ2K_FIXED_POINT | PNJ2K_FLOAT_PLANES | PNJ2K_SRGB | PNJ2K_UPSAMPLE;
    let encode = PNJ2K_ENCODE_REVERSIBLE
        | PNJ2K_ENCODE_FLIP_ROWS
        | PNJ2K_ENCODE_PACKET_LENGTHS
        | PNJ2K_ENCODE_FILL_TRANSPARENT
        | PNJ2K_ENCODE_NO_QUALITY_CAP;
    assert_eq!(decode & encode, 0);
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    for flag in [
        PNJ2K_FLIP_ROWS,
        PNJ2K_FIXED_POINT,
        PNJ2K_FLOAT_PLANES,
        PNJ2K_SRGB,
        PNJ2K_UPSAMPLE,
    ] {
        let p = pnj2k_encode_params {
            flags: flag,
            ..encode_params()
        };
        let mut buf = buffer();
        // SAFETY: valid encoder, source, params and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), &p, &mut buf) };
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
        PNJ2K_ENCODE_NO_QUALITY_CAP,
    ] {
        let mut p = params();
        p.flags = flag;
        let mut img = image(&mut out);
        // SAFETY: valid decoder, data, params and image.
        let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), &p, &mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{flag:#x}");
    }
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
    let enc = Enc(unsafe { pnj2k_encoder_new(&a) });
    let src = source(&px, 16, 16, 3);
    // An image the encoder refuses, so that only a check of `out` first
    // gives PNJ2K_INVALID_ARGUMENT.
    let empty = pnj2k_source { width: 0, ..src };
    let mut bad = buffer();
    bad.struct_size = 1;
    // SAFETY: NULL and a malformed buffer are checked and refused.
    unsafe {
        let s = pnj2k_encode(enc.0, &empty, null(), null_mut());
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", enc.error());
        let s = pnj2k_encode(enc.0, &src, null(), &mut bad);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{}", enc.error());
    }
    assert_eq!(c.allocs.load(Ordering::Relaxed), 0);
    // A buffer an encode filled and nobody freed.
    let mut buf = buffer();
    // SAFETY: valid arguments; the buffer is freed once.
    unsafe {
        assert_eq!(pnj2k_encode(enc.0, &src, null(), &mut buf), PNJ2K_OK);
        let s = pnj2k_encode(enc.0, &src, null(), &mut buf);
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT);
        assert!(enc.error().contains("pnj2k_buffer_free"), "{}", enc.error());
        assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
        pnj2k_buffer_free(&mut buf);
        assert_eq!(pnj2k_encode(enc.0, &src, null(), &mut buf), PNJ2K_OK);
        pnj2k_buffer_free(&mut buf);
    }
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
        let s = unsafe { pnj2k_encode(enc.0, &src, &p, &mut buf) };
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
            let s = pnj2k_encode(enc.0, &src, &p, &mut buf);
            assert_eq!(s, PNJ2K_OK, "{rate}: {}", enc.error());
            pnj2k_buffer_free(&mut buf);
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
        let s = unsafe { pnj2k_resize(enc.0, &source(&px, 1, 3, 1), 1, 3, 0, &mut img) };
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
        let s = unsafe { pnj2k_encode(enc.0, &src, null(), &mut buf) };
        assert_eq!(
            s,
            PNJ2K_INVALID_ARGUMENT,
            "encode {stride}: {}",
            enc.error()
        );
        assert!(buf.data.is_null());
        let mut img = image(&mut out);
        // SAFETY: valid encoder, source and image.
        let s = unsafe { pnj2k_resize(enc.0, &src, 1, 1, 0, &mut img) };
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
    let s = unsafe { pnj2k_encode(enc.0, &src, null(), &mut buf) };
    assert_eq!(s, PNJ2K_INVALID_REQUEST, "{}", enc.error());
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
        let s = unsafe { pnj2k_decode(dec.0, data.as_ptr(), data.len(), null(), &mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{stride}: {}", dec.error());
        let mut img = owned_image();
        img.stride = stride;
        // SAFETY: valid decoder, codestream and image.
        let s = unsafe { pnj2k_codestream_image_info(dec.0, cs.0, null(), &mut img) };
        assert_eq!(s, PNJ2K_INVALID_ARGUMENT, "{stride}: {}", dec.error());
    }
}

/// An encode and a resize take 1 to 16 channels, and refuse any other
/// count alike.
#[test]
fn channel_counts_outside_1_to_16_are_invalid_requests() {
    let px = vec![0u8; 8 * 8 * 300];
    let enc = Enc::new();
    let mut out = vec![0u8; 4 * 4 * 300];
    for channels in [0, 17, 255, 256, 300] {
        let src = source(&px, 8, 8, channels);
        let mut buf = buffer();
        // SAFETY: valid encoder, source and buffer.
        let s = unsafe { pnj2k_encode(enc.0, &src, null(), &mut buf) };
        assert_eq!(s, PNJ2K_INVALID_REQUEST, "encode, {channels} channels");
        assert!(enc.error().contains("1 to 16"), "{}", enc.error());
        let mut img = image(&mut out);
        // SAFETY: valid encoder, source and image.
        let s = unsafe { pnj2k_resize(enc.0, &src, 4, 4, 0, &mut img) };
        assert_eq!(s, PNJ2K_INVALID_REQUEST, "resize, {channels} channels");
        assert!(enc.error().contains("1 to 16"), "{}", enc.error());
    }
    let src = source(&px, 8, 8, 16);
    let mut buf = buffer();
    // SAFETY: valid encoder, source and buffer; the buffer is freed once.
    unsafe {
        assert_eq!(pnj2k_encode(enc.0, &src, null(), &mut buf), PNJ2K_OK);
        pnj2k_buffer_free(&mut buf);
    }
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
    let enc = Enc(unsafe { pnj2k_encoder_new(&a) });
    let mut buf = buffer();
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &mut buf) };
    assert_eq!(s, PNJ2K_OK);
    assert_eq!(c.allocs.load(Ordering::Relaxed), 1);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&mut buf) };
    assert_eq!(c.frees.load(Ordering::Relaxed), 1);
    assert_eq!(c.live.load(Ordering::Relaxed), 0);
    let refusing = Counting {
        refuse: true,
        ..Counting::default()
    };
    let a = allocator(&refusing);
    // SAFETY: as above.
    let enc = Enc(unsafe { pnj2k_encoder_new(&a) });
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 16, 16, 3), null(), &mut buf) };
    assert_eq!(s, PNJ2K_OUT_OF_MEMORY);
    assert!(enc.error().contains("NULL"));
    // A malformed allocator makes no encoder.
    let half = pnj2k_allocator {
        deallocate: None,
        ..allocator(&c)
    };
    // SAFETY: the allocator is checked and refused.
    assert!(unsafe { pnj2k_encoder_new(&half) }.is_null());
}

#[test]
fn encoder_panics_are_caught_at_the_boundary() {
    let px = gradient(8, 8, false);
    let enc = Enc::new();
    let mut buf = buffer();
    hook::arm();
    // SAFETY: valid arguments; the hook panics inside the guard.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), &mut buf) };
    assert_eq!(s, PNJ2K_INTERNAL);
    assert!(enc.error().contains("the test hook"));
    // The encoder works again.
    // SAFETY: valid arguments.
    let s = unsafe { pnj2k_encode(enc.0, &source(&px, 8, 8, 3), null(), &mut buf) };
    assert_eq!(s, PNJ2K_OK);
    let kept = buf;
    hook::arm();
    // SAFETY: the hook's panic is caught; the buffer is left alone.
    unsafe { pnj2k_buffer_free(&mut buf) };
    assert_eq!(buf.data, kept.data);
    // SAFETY: freed once.
    unsafe { pnj2k_buffer_free(&mut buf) };
    hook::arm();
    // SAFETY: the hook panics inside the guard; no encoder is made.
    assert!(unsafe { pnj2k_encoder_new(null()) }.is_null());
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
    let s = unsafe { pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &mut img) };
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
    let s = unsafe { pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 1, &mut img) };
    assert_eq!(s, PNJ2K_OK);
    assert!(out[..6].iter().all(|&v| v == 128 || v == 127), "{out:?}");
    // A buffer too small, a stride too short, NULL pixels, an unknown
    // content, a size of nothing.
    let mut small = [0u8; 4];
    let mut img = image(&mut small);
    // SAFETY: the sizes are checked and refused.
    unsafe {
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &mut img),
            PNJ2K_BUFFER_TOO_SMALL
        );
        let mut img = image(&mut out);
        img.stride = 3;
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &mut img),
            PNJ2K_BUFFER_TOO_SMALL
        );
        let mut img = owned_image();
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        let mut img = image(&mut out);
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 7, &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 0, 1, 0, &mut img),
            PNJ2K_INVALID_REQUEST
        );
        assert_eq!(
            pnj2k_resize(null_mut(), &source(&px, 4, 2, 3), 2, 1, 0, &mut img),
            PNJ2K_INVALID_ARGUMENT
        );
        hook::arm();
        assert_eq!(
            pnj2k_resize(enc.0, &source(&px, 4, 2, 3), 2, 1, 0, &mut img),
            PNJ2K_INTERNAL
        );
    }
}
