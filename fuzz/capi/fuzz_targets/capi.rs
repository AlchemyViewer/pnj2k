//! Fuzzes the C API with input-selected struct sizes, buffer sizes,
//! strides, flags and parameter arrays. Pointers cover exactly the bytes
//! they claim so AddressSanitizer can detect out-of-bounds access in either
//! the library or caller: a component's samples, of whichever type, end
//! where its last row does. The caller's allocator supplies returned memory
//! and may refuse allocations or raise cancellation. All memory must be
//! returned by the end of the run. One run in four makes a pool, of a
//! thread count the input draws, that its decodes, encodes and transcodes
//! each name in their parameters or not.
//!
//! Calls must return a defined status and never `PNJ2K_INTERNAL`, which
//! reports a caught panic. Decoder, encoder and transcoder error messages
//! must be set exactly when calls fail, and a transcoder keeps no warning
//! of a call that failed. A `struct_size` that is not a whole number of
//! words must be refused. Successful struct outputs zero bytes beyond
//! known fields. Failed calls preserve image, buffer and report structs
//! and leave object output pointers NULL. Now and then a pointer is NULL
//! where its count, size or `fields` bit says it holds something, which a
//! call that reads it must refuse as `PNJ2K_INVALID_ARGUMENT`: every
//! argument is checked before the request is weighed. An image is read
//! after the parameters, so a NULL in it may instead meet
//! `PNJ2K_INVALID_REQUEST` where they are refused.
//!
//! Twice the input's first byte gives the number of following bytes used
//! to choose calls. With no choice bytes, defaults decode the remaining
//! input. Remaining bytes supply the codestream or encoder samples.

#![no_main]

#[path = "../../fuzz_targets/held.rs"]
mod held;

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::mem::{offset_of, size_of, size_of_val, zeroed};
use std::ops::RangeInclusive;
use std::ptr::{self, null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::arbitrary::unstructured::Int;
use libfuzzer_sys::fuzz_target;
use pnj2k_capi::*;

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [n, rest @ ..] = input else {
        return;
    };
    let (choices, data) = rest.split_at((usize::from(*n) * 2).min(rest.len()));
    let mut p = Pick(Unstructured::new(choices));
    LEFT.store(p.rarely(0..=64) - 1, Ordering::Relaxed);
    let pool = shared_pool(&mut p);
    match p.int(0u8..=4) {
        0 => decode(&mut p, data),
        1 => encode(&mut p, data),
        2 => encode_components(&mut p, data),
        3 => probe(&mut p, data),
        _ => transcode(&mut p, data),
    }
    if !pool.is_null() {
        POOL.store(null_mut(), Ordering::Relaxed);
        // SAFETY: the pool made for this run, which no call uses now, freed
        // once.
        unsafe { pnj2k_pool_free(pool) };
    }
    let live = LIVE.lock().unwrap();
    assert!(
        live.as_ref().is_none_or(HashMap::is_empty),
        "the caller's allocator still holds {live:?}"
    );
});

/// The choices the input makes.
struct Pick<'a>(Unstructured<'a>);

impl Pick<'_> {
    /// A value in `range`; its start once the choices run out.
    fn int<T: Int>(&mut self, range: RangeInclusive<T>) -> T {
        let start = *range.start();
        self.0.int_in_range(range).unwrap_or(start)
    }

    /// Most often 0, otherwise a value in `range`.
    fn rarely<T: Int + Default>(&mut self, range: RangeInclusive<T>) -> T {
        if self.int(0u8..=3) < 3 {
            T::default()
        } else {
            self.int(range)
        }
    }

    fn bool(&mut self) -> bool {
        self.int(0u8..=1) == 1
    }

    fn f64(&mut self) -> f64 {
        f64::from_bits(self.int(0..=u64::MAX))
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.int(0..=u8::MAX)).collect()
    }
}

/// Zeroed memory of exactly `len` bytes, aligned for every field the API's
/// structs hold, freed on drop.
struct Block {
    ptr: *mut u8,
    len: usize,
}

impl Block {
    fn new(len: usize) -> Self {
        // SAFETY: the layout's size is not zero.
        let ptr = unsafe { alloc_zeroed(Self::layout(len)) };
        assert!(!ptr.is_null());
        Self { ptr, len }
    }

    /// A block holding `bytes`.
    fn of(bytes: &[u8]) -> Self {
        let block = Self::new(bytes.len());
        // SAFETY: the block holds `bytes.len()` bytes; the two do not overlap.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), block.ptr, bytes.len()) };
        block
    }

    /// A block of `len` bytes cycling through `bytes`.
    fn cycled(bytes: &[u8], len: usize) -> Self {
        let block = Self::new(len);
        if !bytes.is_empty() {
            for i in 0..len {
                // SAFETY: `i` lies inside the block.
                unsafe { block.ptr.add(i).write(bytes[i % bytes.len()]) };
            }
        }
        block
    }

    fn at<T>(&self) -> *mut T {
        self.ptr.cast()
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the block holds `len` initialised bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len.max(1), 16).unwrap()
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: allocated with this layout in `new`.
        unsafe { dealloc(self.ptr, Self::layout(self.len)) };
    }
}

/// The size a caller says its `T` is: this header's most often, otherwise
/// an older header's, smaller, which the library may refuse, or a newer
/// one's, larger, with its tail zero or not. Whole words, as C lays a
/// struct of words out, but for one now and then that ends inside a field,
/// which the library must refuse; never less than `struct_size` itself.
fn claimed<T>(p: &mut Pick) -> (usize, bool) {
    let size = size_of::<T>();
    let words = 8 * p.int(1usize..=4);
    match p.int(0u8..=16) {
        0..=11 => (size, false),
        12 => (size.saturating_sub(words).max(8), false),
        13 => (size + words, false),
        14 => (size + words, true),
        15 => (size + p.int(1usize..=7) - 8 * usize::from(p.bool()), false),
        _ => (8, false),
    }
}

/// `value` as a caller claiming one of `claimed`'s sizes lays it out.
fn versioned<T>(p: &mut Pick, value: &T) -> Block {
    versioned_array(p, std::slice::from_ref(value))
}

/// `values` as a caller lays an array of them out: one after another at
/// the size it claims for each, every one opening with that size.
fn versioned_array<T>(p: &mut Pick, values: &[T]) -> Block {
    let (len, noisy) = claimed::<T>(p);
    let block = Block::new(len * values.len().max(1));
    for (i, value) in values.iter().enumerate() {
        // SAFETY: element `i` lies inside the block at `i * len`, and both
        // hold `len.min(size)` bytes; `len` need not be whole words.
        unsafe {
            let at = block.ptr.add(i * len);
            ptr::copy_nonoverlapping(
                (value as *const T).cast::<u8>(),
                at,
                len.min(size_of::<T>()),
            );
            at.cast::<usize>().write_unaligned(len);
            if noisy {
                for j in size_of::<T>()..len {
                    at.add(j).write(p.int(0..=u8::MAX));
                }
            }
        }
    }
    block
}

/// A `T` the library only fills, at a size the caller claims, holding
/// what the caller left in it before, which the library must overwrite.
fn out<T>(p: &mut Pick) -> Block {
    let block = cleared::<T>(p);
    // SAFETY: the block holds at least 8 bytes, `struct_size` among them.
    unsafe { ptr::write_bytes(block.ptr.add(8), 0xa5, block.len - 8) };
    block
}

/// A zeroed `T` for the library to read and then fill, at a size the
/// caller claims, as the header asks of an image or a buffer.
fn cleared<T>(p: &mut Pick) -> Block {
    // SAFETY: the API's structs hold integers, raw pointers and nullable
    // function pointers alone, for which zero is a value.
    versioned(p, &unsafe { zeroed::<T>() })
}

/// `s`, which must be a status the library names, and not a panic it
/// caught.
fn named(s: pnj2k_status) -> pnj2k_status {
    assert_ne!(
        s, PNJ2K_INTERNAL,
        "a panic, or an error the C API does not name"
    );
    // SAFETY: the library's strings are NUL-terminated and static.
    let message = unsafe { CStr::from_ptr(pnj2k_status_message(s)) };
    assert_ne!(message.to_bytes(), b"unknown status", "status {s}");
    s
}

/// `s`, of a parse, extend, reach, image info or decode on `dec`, whose
/// message must be the failure's, or empty after a success.
fn said(dec: *const pnj2k_decoder, s: pnj2k_status) -> pnj2k_status {
    // SAFETY: a live decoder; its message lives until its next call.
    let message = unsafe { CStr::from_ptr(pnj2k_decoder_last_error(dec)) };
    assert_eq!(
        message.is_empty(),
        named(s) == PNJ2K_OK,
        "{message:?} after status {s}"
    );
    s
}

/// As `said`, of an encode or resize on `enc`.
fn encoded(enc: *const pnj2k_encoder, s: pnj2k_status) -> pnj2k_status {
    // SAFETY: as in `said`.
    let message = unsafe { CStr::from_ptr(pnj2k_encoder_last_error(enc)) };
    assert_eq!(
        message.is_empty(),
        named(s) == PNJ2K_OK,
        "{message:?} after status {s}"
    );
    s
}

/// Where a call reads `data`: its bytes, or now and then NULL for a length
/// that holds some, which every call taking data checks before anything
/// but its other arguments; and whether it is NULL.
fn data_at(p: &mut Pick, data: &[u8]) -> (*const u8, bool) {
    if !data.is_empty() && p.int(0u8..=31) == 31 {
        (null(), true)
    } else {
        (data.as_ptr(), false)
    }
}

/// `s`, of a call handed a NULL pointer whose count says it holds
/// something, and which it reads, where `hole` is set: refused as an
/// invalid argument, or, where `request` allows it, as an invalid request
/// or image found before the pointer was read.
fn holed(s: pnj2k_status, hole: bool, request: bool) -> pnj2k_status {
    if hole {
        assert!(
            s == PNJ2K_INVALID_ARGUMENT
                || (request && matches!(s, PNJ2K_INVALID_REQUEST | PNJ2K_INVALID_IMAGE)),
            "status {s} for a NULL pointer with a count"
        );
    }
    s
}

/// `s`, of a call given each of `structs` alone, not in an array: a
/// failure where one claims a size that is not whole words.
fn refused(s: pnj2k_status, structs: &[&Block]) -> pnj2k_status {
    if let Some(b) = structs.iter().find(|b| b.len % 8 != 0) {
        assert_ne!(s, PNJ2K_OK, "a struct of {} bytes was taken", b.len);
    }
    s
}

/// Checks that a call that filled `block` as a `T` zeroed its bytes past
/// the `T` this library knows.
fn zero_past<T>(block: &Block) {
    let past = block.bytes().get(size_of::<T>()..).unwrap_or_default();
    assert!(
        past.iter().all(|&b| b == 0),
        "{} bytes past the fields not zeroed",
        std::any::type_name::<T>()
    );
}

/// `s`, of a call given `block`, an `out` struct, to fill as a `T` alone.
fn wrote<T>(s: pnj2k_status, block: &Block) -> pnj2k_status {
    if refused(named(s), &[block]) == PNJ2K_OK {
        zero_past::<T>(block);
    }
    s
}

/// `s`, of a call that fills `block` as a `T`, which held `before`: where
/// it succeeded, the bytes past the `T` this library knows are zero; where
/// it failed, the struct is as it was.
fn filled<T>(s: pnj2k_status, block: &Block, before: &[u8]) -> pnj2k_status {
    if s == PNJ2K_OK {
        zero_past::<T>(block);
    } else {
        assert_eq!(
            block.bytes(),
            before,
            "a failed call changed its {}",
            std::any::type_name::<T>()
        );
    }
    s
}

/// What the library wrote into `block`, as far as the block reaches.
fn read_back<T>(block: &Block) -> T {
    // SAFETY: as in `out`.
    let mut value = unsafe { zeroed::<T>() };
    // SAFETY: both hold `block.len.min(size)` bytes; they do not overlap.
    unsafe {
        ptr::copy_nonoverlapping(
            block.ptr,
            (&raw mut value).cast::<u8>(),
            block.len.min(size_of::<T>()),
        );
    }
    value
}

/// Checks that the library gave a C string.
fn text(s: *const c_char) {
    assert!(!s.is_null());
    // SAFETY: the library's strings are NUL-terminated and outlive this.
    let _ = unsafe { CStr::from_ptr(s) }.to_bytes().len();
}

/// Allocations the caller's allocator makes before it refuses one, less
/// one; negative never refuses.
static LEFT: AtomicIsize = AtomicIsize::new(-1);

/// The caller's allocator's live allocations: each one's size and
/// alignment, by address.
static LIVE: Mutex<Option<HashMap<usize, (usize, usize)>>> = Mutex::new(None);

/// Allocations the caller's allocator makes before it raises `TOKEN`, less
/// one; negative never raises.
static RAISE_IN: AtomicIsize = AtomicIsize::new(-1);

/// The cancellation token of the decode under way, taken, and so NULL,
/// once the allocator raises it.
static TOKEN: AtomicPtr<pnj2k_cancel> = AtomicPtr::new(null_mut());

/// The run's pool, NULL where it has none.
static POOL: AtomicPtr<pnj2k_pool> = AtomicPtr::new(null_mut());

unsafe extern "C" fn allocate(_: *mut c_void, size: usize, align: usize) -> *mut c_void {
    if RAISE_IN.fetch_sub(1, Ordering::Relaxed) == 0 {
        let token = TOKEN.swap(null_mut(), Ordering::Relaxed);
        if !token.is_null() {
            // SAFETY: a token from `pnj2k_cancel_new`, freed only after the
            // decode it was given to, and after it is taken back from here.
            unsafe { pnj2k_cancel_raise(token) };
        }
    }
    if LEFT.fetch_sub(1, Ordering::Relaxed) == 0 {
        return null_mut();
    }
    let Ok(layout) = Layout::from_size_align(size.max(1), align) else {
        return null_mut();
    };
    // SAFETY: the layout's size is not zero.
    let ptr = unsafe { alloc(layout) };
    if !ptr.is_null() {
        let mut live = LIVE.lock().unwrap();
        live.get_or_insert_with(HashMap::new)
            .insert(ptr as usize, (size, align));
    }
    ptr.cast()
}

unsafe extern "C" fn deallocate(_: *mut c_void, ptr: *mut c_void, size: usize, align: usize) {
    if ptr.is_null() {
        return;
    }
    let held = LIVE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .remove(&(ptr as usize));
    assert_eq!(
        held,
        Some((size, align)),
        "freed with another size or alignment"
    );
    // SAFETY: allocated in `allocate` with this layout, checked above.
    unsafe {
        dealloc(
            ptr.cast(),
            Layout::from_size_align_unchecked(size.max(1), align),
        )
    };
}

/// The allocator a decoder or encoder is made with: none, or the counting
/// one above, its functions sometimes missing.
fn allocator(p: &mut Pick) -> Option<Block> {
    if !p.bool() {
        return None;
    }
    // SAFETY: as in `out`.
    let mut a: pnj2k_allocator = unsafe { zeroed() };
    a.allocate = (p.int(0u8..=7) != 7).then_some(allocate as _);
    a.deallocate = (p.int(0u8..=7) != 7).then_some(deallocate as _);
    Some(versioned(p, &a))
}

fn ptr_of<T>(block: &Option<Block>) -> *const T {
    block.as_ref().map_or(null(), |b| b.at())
}

/// Checks that a decoder or an encoder, `made`, was refused where its
/// allocator claims a size that is not whole words.
fn made_with(made: bool, alloc: &Option<Block>) {
    if let Some(a) = alloc.as_ref().filter(|a| a.len % 8 != 0) {
        assert!(!made, "an allocator of {} bytes was taken", a.len);
    }
}

/// The run's pool, made once for one run in four and kept in `POOL` for
/// its decodes and encodes: of 1 to 4 threads, or now and then of 0, as
/// many as the machine runs at once. NULL for the other runs.
fn shared_pool(p: &mut Pick) -> *mut pnj2k_pool {
    // SAFETY: NULL, which is no pool's.
    assert_eq!(unsafe { pnj2k_pool_threads(null()) }, 0);
    if p.int(0u8..=3) != 3 {
        return null_mut();
    }
    let asked: u32 = if p.int(0u8..=7) == 7 { 0 } else { p.int(1..=4) };
    let pool = pnj2k_pool_new(asked);
    assert!(!pool.is_null(), "no pool of {asked} threads");
    let most = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let threads = if asked == 0 { most } else { asked.min(most) };
    // SAFETY: the pool made above.
    assert_eq!(unsafe { pnj2k_pool_threads(pool) }, threads);
    POOL.store(pool, Ordering::Relaxed);
    pool
}

/// The pool a decode or an encode names: the run's, where it has one and
/// the input says, or NULL for the decoder's or encoder's own threads.
fn pool_of(p: &mut Pick) -> *const pnj2k_pool {
    let pool = POOL.load(Ordering::Relaxed);
    if !pool.is_null() && p.bool() {
        pool
    } else {
        null()
    }
}

/// Parse limits that hold a decode to the fuzzer's time and memory, smaller
/// still where the input says.
fn parse_params(p: &mut Pick) -> pnj2k_parse_params {
    // SAFETY: as in `out`.
    let mut params: pnj2k_parse_params = unsafe { zeroed() };
    params.mode = p.rarely(1..=2);
    params.max_area = 1 << (20 - p.rarely(0..=16));
    params.max_components = 8 - p.rarely(0..=7);
    params.max_tiles = 1024 >> p.rarely(0..=10);
    params.max_code_blocks = 1 << (14 - p.rarely(0..=14));
    params.max_decoded_bytes = 64 << (20 - p.rarely(0..=20));
    params.max_width = p.rarely(1..=4096);
    params.max_height = p.rarely(1..=4096);
    params.max_progression_volumes = p.rarely(1..=64);
    params.max_layout_bytes = p.rarely(1..=1 << 24);
    params
}

fn decode_params(
    p: &mut Pick,
    parse: *const pnj2k_parse_params,
    cancel: *const pnj2k_cancel,
) -> pnj2k_decode_params {
    // SAFETY: as in `out`.
    let mut params: pnj2k_decode_params = unsafe { zeroed() };
    params.parse = parse;
    params.cancel = cancel;
    params.reduce = p.rarely(1..=40);
    params.first_component = p.rarely(1..=9);
    params.component_count = p.rarely(1..=9);
    params.format = p.rarely(1..=9);
    params.flags = p.rarely(1..=63) | (p.rarely(0..=7) << 5);
    params.layers = p.rarely(1..=70000);
    if p.int(0u8..=3) == 3 {
        params.region_x = p.int(0..=300);
        params.region_y = p.int(0..=300);
        params.region_width = p.int(0..=300);
        params.region_height = p.int(0..=300);
    }
    params.threads = p.rarely(1..=3);
    params.reserved = u32::from(p.int(0u8..=31) == 31);
    params.pool = pool_of(p);
    params
}

/// Where a decode writes: the library's memory (pixels NULL), or the
/// caller's, of a stride and size near what `info` asks, or anything where
/// nothing is known. The pixels' block, where the caller's, is the second.
fn image(p: &mut Pick, info: Option<&pnj2k_image>) -> (Block, Option<Block>) {
    // SAFETY: as in `out`.
    let mut image: pnj2k_image = unsafe { zeroed() };
    let mut pixels = None;
    if p.int(0u8..=3) != 3 {
        let (stride, size) = match info {
            Some(i) => (i.stride, i.size),
            None => (p.int(0..=1024), p.int(0..=1 << 16)),
        };
        let stride = match p.int(0u8..=7) {
            0..=3 => stride,
            4 => 0,
            5 => stride + p.int(1..=64),
            6 => stride.saturating_sub(1),
            _ => p.int(0..=usize::MAX),
        };
        let rows = usize::try_from(info.map_or(1, |i| i.height)).unwrap_or(1);
        let need = match (stride, info) {
            (0, _) | (_, None) => size,
            (s, Some(i)) => s
                .saturating_mul(rows.saturating_sub(1))
                .saturating_add(i.stride),
        };
        let len = match p.int(0u8..=7) {
            0..=4 => need,
            5 => need.saturating_add(p.int(1..=64)),
            6 => need.saturating_sub(p.int(1..=64)),
            _ => p.int(0..=1 << 16),
        }
        .min(1 << 28);
        let block = Block::new(len);
        image.pixels = block.at();
        image.size = len;
        image.stride = stride;
        pixels = Some(block);
    }
    (versioned(p, &image), pixels)
}

/// Gives back a decode's image where the library's memory holds it.
fn free_image(image: &Block) {
    // SAFETY: the image the decode wrote, freed once.
    unsafe { pnj2k_image_free(image.at()) };
}

fn decode(p: &mut Pick, data: &[u8]) {
    let alloc = allocator(p);
    // SAFETY: NULL or an allocator struct of the size it claims.
    let dec = unsafe { pnj2k_decoder_new(ptr_of(&alloc)) };
    made_with(!dec.is_null(), &alloc);
    if dec.is_null() {
        return;
    }
    // The decode's cancellation token, chosen here, where the choice's
    // place in the input does not move with the image's components.
    let cancel = (p.int(0u8..=7) == 7).then(|| pnj2k_cancel_new());
    let mut raised = false;
    if let Some(token) = cancel {
        if p.bool() {
            raised = true;
            // SAFETY: the token made above.
            unsafe { pnj2k_cancel_raise(token) };
        }
        // Or the caller's allocator raises it during the decode.
        TOKEN.store(token, Ordering::Relaxed);
        RAISE_IN.store(p.int(0..=8) - 1, Ordering::Relaxed);
    }
    let token = cancel.unwrap_or(null_mut());
    let parse_value = parse_params(p);
    let parse = versioned(p, &parse_value);
    let cut = match p.int(0u8..=3) {
        0..=2 => data.len(),
        _ => data.len() * usize::from(p.int(0u8..=254)) / 255,
    };
    // Now and then the main header alone, as the first bytes of a stream.
    let parse_fn = if p.int(0u8..=7) == 7 {
        pnj2k_codestream_parse_main_header
    } else {
        pnj2k_codestream_parse
    };
    let (at, missing) = data_at(p, &data[..cut]);
    // Not NULL, so that a failed parse is seen to clear it.
    let mut cs = ptr::NonNull::dangling().as_ptr();
    // SAFETY: valid decoder, data, params and out pointer.
    let parsed = unsafe { parse_fn(dec, at, cut, parse.at(), &mut cs) };
    if refused(holed(said(dec, parsed), missing, false), &[&parse]) == PNJ2K_OK {
        describe(p, dec, cs, &data[..cut]);
        let mut held = cut;
        match p.int(0u8..=2) {
            0 => {}
            1 => {
                let (at, missing) = data_at(p, data);
                // SAFETY: valid decoder and codestream; `data` opens with the
                // bytes it was parsed from.
                let s = unsafe { pnj2k_codestream_extend(dec, cs, at, data.len()) };
                if holed(said(dec, s), missing, false) == PNJ2K_OK {
                    held = data.len();
                }
            }
            _ => {
                // Two parse_again calls on the same codestream so the second
                // exercises the main-header reuse walk (`parse_past_main_header`).
                let (at_cut, missing_cut) = data_at(p, &data[..cut]);
                // SAFETY: valid decoder, codestream and data.
                let s = unsafe { pnj2k_codestream_parse_again(dec, cs, at_cut, cut) };
                if holed(said(dec, s), missing_cut, false) == PNJ2K_OK {
                    held = cut;
                }
                let (at, missing) = data_at(p, data);
                // SAFETY: valid decoder, codestream and data.
                let s = unsafe { pnj2k_codestream_parse_again(dec, cs, at, data.len()) };
                if holed(said(dec, s), missing, false) == PNJ2K_OK {
                    held = data.len();
                }
            }
        }
        decode_parsed(p, dec, cs, &data[..held], &parse, token);
        // SAFETY: the codestream the parse made, freed once.
        unsafe { pnj2k_codestream_free(cs) };
    } else {
        assert!(cs.is_null());
        let params_value = decode_params(p, parse.at(), token);
        let params = versioned(p, &params_value);
        // Two one-shot decodes on the same decoder so `parse_one_shot`'s reuse
        // branch (including restoring a kept codestream after a failure) runs.
        for slice in [&data[..cut], data] {
            let (img, _pixels) = image(p, None);
            let before = img.bytes().to_vec();
            let (at, missing) = data_at(p, slice);
            // SAFETY: valid decoder, data, params and image.
            let s = unsafe { pnj2k_decode(dec, at, slice.len(), params.at(), img.at()) };
            let s = holed(said(dec, s), missing, false);
            let s = filled::<pnj2k_image>(refused(s, &[&params, &img]), &img, &before);
            if s == PNJ2K_OK {
                free_image(&img);
            }
        }
    }
    if let Some(token) = cancel {
        // Taken back from the allocator, NULL where it raised the token.
        raised |= TOKEN.swap(null_mut(), Ordering::Relaxed).is_null();
        RAISE_IN.store(-1, Ordering::Relaxed);
        // SAFETY: the token made above, freed once, after the decodes.
        unsafe {
            assert_eq!(pnj2k_cancel_is_raised(token), raised);
            pnj2k_cancel_reset(token);
            assert!(!pnj2k_cancel_is_raised(token));
            pnj2k_cancel_free(token);
        }
    }
    // SAFETY: valid decoder.
    text(unsafe { pnj2k_decoder_last_error(dec) });
    warnings(p, dec);
    // SAFETY: the decoder made above, freed once.
    unsafe { pnj2k_decoder_free(dec) };
}

/// Everything a codestream says of itself, and one index past each list.
fn describe(p: &mut Pick, dec: *mut pnj2k_decoder, cs: *mut pnj2k_codestream, data: &[u8]) {
    let info = out::<pnj2k_info>(p);
    // SAFETY: valid codestream and out struct, as in every call below.
    let s = unsafe { pnj2k_codestream_info(cs, info.at()) };
    let components = if wrote::<pnj2k_info>(s, &info) == PNJ2K_OK {
        read_back::<pnj2k_info>(&info).components as usize
    } else {
        0
    };
    for i in 0..=components.min(16) {
        let c = out::<pnj2k_component>(p);
        // SAFETY: as above.
        wrote::<pnj2k_component>(unsafe { pnj2k_codestream_component(cs, i, c.at()) }, &c);
    }
    // SAFETY: as above.
    let comments = unsafe { pnj2k_codestream_comment_count(cs) };
    for i in 0..=comments.min(16) {
        let c = out::<pnj2k_comment>(p);
        // SAFETY: as above.
        let s = unsafe { pnj2k_codestream_comment(cs, i, c.at()) };
        if wrote::<pnj2k_comment>(s, &c) == PNJ2K_OK {
            let comment = read_back::<pnj2k_comment>(&c);
            if comment.len > 0 && c.len >= size_of::<pnj2k_comment>() {
                // SAFETY: the comment's bytes live as long as the codestream.
                let bytes = unsafe { std::slice::from_raw_parts(comment.data, comment.len) };
                let _ = bytes.iter().map(|&b| usize::from(b)).sum::<usize>();
            }
        }
    }
    let reach = out::<pnj2k_reach>(p);
    let (at, missing) = data_at(p, data);
    // SAFETY: valid decoder, codestream, data and out struct.
    let s = unsafe { pnj2k_codestream_reach(dec, cs, at, data.len(), reach.at()) };
    wrote::<pnj2k_reach>(holed(said(dec, s), missing, false), &reach);

    // Where the layers end: no more of them written than there is room for,
    // each past the one before and within the data.
    let mut ends = [u64::MAX; 8];
    let capacity = p.int(0usize..=ends.len());
    let mut count = usize::MAX;
    // SAFETY: valid decoder, codestream and data, and room for what
    // `capacity` says.
    let s = unsafe {
        pnj2k_codestream_layer_ends(
            dec,
            cs,
            data.as_ptr(),
            data.len(),
            ends.as_mut_ptr(),
            capacity,
            &raw mut count,
        )
    };
    if said(dec, s) == PNJ2K_OK {
        let held = count.min(capacity);
        assert!(ends[held..].iter().all(|&e| e == u64::MAX), "{ends:?}");
        assert!(ends[..held].is_sorted(), "{ends:?}");
        assert!(ends[..held].iter().all(|&e| e <= data.len() as u64));
    } else {
        assert_eq!(count, usize::MAX, "a failed call wrote its count");
    }
}

fn decode_parsed(
    p: &mut Pick,
    dec: *mut pnj2k_decoder,
    cs: *mut pnj2k_codestream,
    data: &[u8],
    parse: &Block,
    cancel: *mut pnj2k_cancel,
) {
    let params_value = decode_params(p, parse.at(), cancel);
    let params = versioned(p, &params_value);
    let info_out = cleared::<pnj2k_image>(p);
    let before = info_out.bytes().to_vec();
    // SAFETY: valid decoder, codestream, params and out struct.
    let s = unsafe { pnj2k_codestream_image_info(dec, cs, params.at(), info_out.at()) };
    let s = refused(said(dec, s), &[&params, &info_out]);
    let info = (filled::<pnj2k_image>(s, &info_out, &before) == PNJ2K_OK)
        .then(|| read_back::<pnj2k_image>(&info_out));
    match p.int(0u8..=3) {
        0 | 1 => {
            let (img, _pixels) = image(p, info.as_ref());
            let before = img.bytes().to_vec();
            let (at, missing) = data_at(p, data);
            // SAFETY: valid decoder, codestream, data, params and image.
            let s = unsafe {
                if p.int(0u8..=1) == 0 {
                    pnj2k_codestream_decode(dec, cs, at, data.len(), params.at(), img.at())
                } else {
                    pnj2k_decode(dec, at, data.len(), params.at(), img.at())
                }
            };
            let s = refused(holed(said(dec, s), missing, false), &[&params, &img]);
            if filled::<pnj2k_image>(s, &img, &before) == PNJ2K_OK {
                free_image(&img);
            }
            if p.bool() {
                let (img2, _pixels2) = image(p, info.as_ref());
                let before2 = img2.bytes().to_vec();
                let (at2, missing2) = data_at(p, data);
                // SAFETY: valid decoder, data, params and image.
                let s2 = unsafe { pnj2k_decode(dec, at2, data.len(), params.at(), img2.at()) };
                let s2 = refused(holed(said(dec, s2), missing2, false), &[&params, &img2]);
                if filled::<pnj2k_image>(s2, &img2, &before2) == PNJ2K_OK {
                    free_image(&img2);
                }
            }
        }
        _ => {
            // Not NULL, so that a failed decode is seen to clear it.
            let mut planes = ptr::NonNull::dangling().as_ptr();
            let (at, missing) = data_at(p, data);
            // SAFETY: valid decoder, codestream, data, params and out pointer.
            let s = unsafe {
                if p.bool() {
                    pnj2k_codestream_decode_planes(
                        dec,
                        cs,
                        at,
                        data.len(),
                        params.at(),
                        &mut planes,
                    )
                } else {
                    pnj2k_decode_planes(dec, at, data.len(), params.at(), &mut planes)
                }
            };
            if refused(holed(said(dec, s), missing, false), &[&params]) == PNJ2K_OK {
                // SAFETY: the planes the decode made, freed once.
                unsafe {
                    let count = pnj2k_planes_count(planes);
                    for i in 0..=count {
                        let plane = out::<pnj2k_plane>(p);
                        wrote::<pnj2k_plane>(pnj2k_planes_get(planes, i, plane.at()), &plane);
                    }
                    pnj2k_planes_free(planes);
                }
            } else {
                assert!(planes.is_null());
            }
        }
    }
    let reach = out::<pnj2k_reach>(p);
    // SAFETY: valid decoder and out struct.
    wrote::<pnj2k_reach>(unsafe { pnj2k_decoder_reach(dec, reach.at()) }, &reach);
}

/// Every warning the last decode gave, and one past them.
fn warnings(p: &mut Pick, dec: *mut pnj2k_decoder) {
    // SAFETY: valid decoder and out structs.
    unsafe {
        let count = pnj2k_decoder_warning_count(dec);
        for i in 0..=count.min(64) {
            let w = out::<pnj2k_warning>(p);
            wrote::<pnj2k_warning>(pnj2k_decoder_warning(dec, i, w.at()), &w);
        }
    }
}

fn probe(p: &mut Pick, data: &[u8]) {
    let info = out::<pnj2k_info>(p);
    let (at, missing) = data_at(p, data);
    // SAFETY: valid data and out struct.
    let s = unsafe { pnj2k_probe(at, data.len(), info.at()) };
    wrote::<pnj2k_info>(holed(s, missing, false), &info);
    text(pnj2k_version());
    text(pnj2k_version_string());
    text(pnj2k_status_message(p.int(0..=u32::MAX)));
    assert_eq!(pnj2k_abi_version(), PNJ2K_ABI_VERSION);
    // A probe under limits, which takes them as a parse does.
    let parse_value = parse_params(p);
    let parse = versioned(p, &parse_value);
    let info = out::<pnj2k_info>(p);
    let (at, missing) = data_at(p, data);
    // SAFETY: valid data, params and out struct.
    let s = unsafe { pnj2k_probe_with_limits(at, data.len(), parse.at(), info.at()) };
    if refused(holed(named(s), missing, false), &[&parse, &info]) == PNJ2K_OK {
        zero_past::<pnj2k_info>(&info);
    }
}

/// `s`, of a transcode on `tr`, whose message must be the failure's, or
/// empty after a success; and whose warnings, after a failure, are none.
fn transcoded(tr: *const pnj2k_transcoder, s: pnj2k_status) -> pnj2k_status {
    // SAFETY: as in `said`.
    let message = unsafe { CStr::from_ptr(pnj2k_transcoder_last_error(tr)) };
    assert_eq!(
        message.is_empty(),
        named(s) == PNJ2K_OK,
        "{message:?} after status {s}"
    );
    if s != PNJ2K_OK {
        // SAFETY: a live transcoder.
        assert_eq!(unsafe { pnj2k_transcoder_warning_count(tr) }, 0);
    }
    s
}

fn transcode_params(p: &mut Pick) -> pnj2k_transcode_params {
    // SAFETY: as in `out`.
    let mut t: pnj2k_transcode_params = unsafe { zeroed() };
    t.layers = p.rarely(1..=3);
    t.magnitude_bound = match p.int(0u8..=7) {
        0..=3 => 0,
        4 | 5 => p.int(8..=74),
        6 => p.int(1..=300),
        _ => p.int(0..=u32::MAX),
    };
    t.threads = p.rarely(1..=3);
    t.reserved = u32::from(p.int(0u8..=31) == 31);
    t.pool = pool_of(p);
    t
}

/// The `PNJ2K_TRANSCODE_*` flags this header names.
const REPAIRS: u32 = PNJ2K_TRANSCODE_HEADERS
    | PNJ2K_TRANSCODE_MISSING_TILES
    | PNJ2K_TRANSCODE_PACKETS
    | PNJ2K_TRANSCODE_CODE_BLOCKS
    | PNJ2K_TRANSCODE_COLOUR_TRANSFORM
    | PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH
    | PNJ2K_TRANSCODE_PROGRESSION_SAMPLING
    | PNJ2K_TRANSCODE_PROGRESSION_VOLUMES
    | PNJ2K_TRANSCODE_BOXES
    | PNJ2K_TRANSCODE_PASSED_THROUGH
    | PNJ2K_TRANSCODE_BOXES_LEFT_OUT
    | PNJ2K_TRANSCODE_REGION_SHIFT
    | PNJ2K_TRANSCODE_BACKGROUND_BITS;

/// Parses the data, or a prefix of it, now and then strictly, and
/// transcodes it: by a transcoder with the caller's allocator or none,
/// with parameters or none, into a buffer, with a report or none. Where it
/// succeeds the output is decoded back and given back, and the warnings,
/// and one past them, are read.
fn transcode(p: &mut Pick, data: &[u8]) {
    // SAFETY: NULL asks for the system allocator.
    let dec = unsafe { pnj2k_decoder_new(null()) };
    assert!(!dec.is_null());
    let parse_value = parse_params(p);
    let parse = versioned(p, &parse_value);
    let cut = match p.int(0u8..=3) {
        0..=2 => data.len(),
        _ => data.len() * usize::from(p.int(0u8..=254)) / 255,
    };
    let data = &data[..cut];
    let mut cs = null_mut();
    // SAFETY: valid decoder, data, params and out pointer.
    let s = unsafe { pnj2k_codestream_parse(dec, data.as_ptr(), cut, parse.at(), &mut cs) };
    if refused(said(dec, s), &[&parse]) == PNJ2K_OK {
        let strict = parse_value.mode == pnj2k_mode::PNJ2K_MODE_STRICT as u32;
        transcode_parsed(p, cs, data, strict);
        // SAFETY: the codestream the parse made, freed once.
        unsafe { pnj2k_codestream_free(cs) };
    }
    // SAFETY: the decoder made above, freed once.
    unsafe { pnj2k_decoder_free(dec) };
}

/// Transcodes `cs`, parsed from `data` strictly where `strict` says.
///
/// A transcode that succeeds sets none but the flags of `REPAIRS`; one
/// that says it passed its input through gives the input as it is; and one
/// of a codestream parsed strictly keeps no warning, a strict decode having
/// refused what it would have warned of.
fn transcode_parsed(p: &mut Pick, cs: *const pnj2k_codestream, data: &[u8], strict: bool) {
    let alloc = allocator(p);
    // SAFETY: NULL or an allocator struct of the size it claims.
    let tr = unsafe { pnj2k_transcoder_new(ptr_of(&alloc)) };
    made_with(!tr.is_null(), &alloc);
    if tr.is_null() {
        return;
    }
    let params = p
        .bool()
        .then(|| transcode_params(p))
        .map(|t| versioned(p, &t));
    let buf = cleared::<pnj2k_buffer>(p);
    let before = buf.bytes().to_vec();
    let report = p.bool().then(|| out::<pnj2k_transcode_report>(p));
    let report_before = report.as_ref().map(|r| r.bytes().to_vec());
    let (at, missing) = data_at(p, data);
    // SAFETY: a valid transcoder, codestream, data, params or NULL, buffer
    // and report or NULL.
    let s = unsafe {
        pnj2k_transcode(
            tr,
            cs,
            at,
            data.len(),
            ptr_of(&params),
            buf.at(),
            ptr_of::<pnj2k_transcode_report>(&report).cast_mut(),
        )
    };
    let s = holed(transcoded(tr, s), missing, false);
    // From the bytes in one call, lenient or strict as the codestream is,
    // under the default limits: what the two calls gave, where they gave
    // anything.
    if s == PNJ2K_OK && params.is_none() && p.bool() {
        // SAFETY: integers and raw pointers, for which zeros are values.
        let mut parse: pnj2k_parse_params = unsafe { zeroed() };
        parse.struct_size = size_of::<pnj2k_parse_params>();
        parse.mode = u32::from(strict);
        // SAFETY: as above.
        let mut once: pnj2k_buffer = unsafe { zeroed() };
        once.struct_size = size_of::<pnj2k_buffer>();
        // SAFETY: a valid transcoder, data, parse parameters and buffer.
        let again = unsafe {
            pnj2k_transcode_data(
                tr,
                data.as_ptr(),
                data.len(),
                &raw const parse,
                null(),
                &raw mut once,
                null_mut(),
            )
        };
        if transcoded(tr, again) == PNJ2K_OK {
            let first = read_back::<pnj2k_buffer>(&buf);
            // SAFETY: the bytes the two calls handed out, not yet freed.
            let (a, b) = unsafe {
                (
                    std::slice::from_raw_parts(first.data, first.len),
                    std::slice::from_raw_parts(once.data, once.len),
                )
            };
            assert!(a == b, "one call and two gave other bytes");
            // SAFETY: the buffer the call filled, freed once.
            unsafe { pnj2k_buffer_free(&raw mut once) };
        }
    }
    let mut structs = vec![&buf];
    structs.extend(&params);
    structs.extend(&report);
    let s = refused(s, &structs);
    // What the report says it repaired or carried, where there is one.
    let mut repairs = None;
    if let (Some(r), Some(before)) = (&report, &report_before)
        && filled::<pnj2k_transcode_report>(s, r, before) == PNJ2K_OK
    {
        let flags = read_back::<pnj2k_transcode_report>(r).repairs;
        assert_eq!(flags & !REPAIRS, 0, "repairs {flags:#x} name no flag");
        repairs = Some(flags);
    }
    if filled::<pnj2k_buffer>(s, &buf, &before) == PNJ2K_OK {
        let bytes = read_back::<pnj2k_buffer>(&buf);
        if repairs.is_some_and(|r| r & PNJ2K_TRANSCODE_PASSED_THROUGH != 0) {
            // SAFETY: the buffer's bytes, which live until it is freed.
            let output = unsafe { std::slice::from_raw_parts(bytes.data, bytes.len) };
            assert!(output == data, "an input passed through changed");
        }
        if strict {
            // SAFETY: a live transcoder.
            assert_eq!(unsafe { pnj2k_transcoder_warning_count(tr) }, 0);
        }
        // SAFETY: a decoder with the library's allocator, the buffer's
        // bytes, and an image for the library to allocate.
        unsafe {
            let dec = pnj2k_decoder_new(null());
            let parse_value = parse_params(p);
            let parse = versioned(p, &parse_value);
            let params_value = decode_params(p, parse.at(), null());
            let params = versioned(p, &params_value);
            let (img, _pixels) = image(p, None);
            let before = img.bytes().to_vec();
            let s = pnj2k_decode(dec, bytes.data, bytes.len, params.at(), img.at());
            let s = refused(said(dec, s), &[&params, &img]);
            if filled::<pnj2k_image>(s, &img, &before) == PNJ2K_OK {
                free_image(&img);
            }
            pnj2k_decoder_free(dec);
            pnj2k_buffer_free(buf.at());
        }
    }
    // SAFETY: a live transcoder and out structs.
    unsafe {
        let count = pnj2k_transcoder_warning_count(tr);
        for i in 0..=count.min(64) {
            let w = out::<pnj2k_warning>(p);
            wrote::<pnj2k_warning>(pnj2k_transcoder_warning(tr, i, w.at()), &w);
        }
        text(pnj2k_transcoder_last_error(tr));
        pnj2k_transcoder_free(tr);
    }
}

/// The blocks a set of parameters points into, held until the call, and
/// whether a NULL pointer whose count says it holds something, and which
/// the call reads, lies among them.
#[derive(Default)]
struct Held {
    blocks: Vec<Block>,
    /// One in the codestream's parameters.
    codestream_hole: bool,
    /// One in the JP2 header's.
    jp2_hole: bool,
}

impl Held {
    /// Whether the input leaves an array that holds something NULL, `read`
    /// saying whether and where the call reads it.
    fn hole(&mut self, p: &mut Pick, read: Read) -> bool {
        if p.int(0u8..=31) != 31 {
            return false;
        }
        match read {
            Read::Never => {}
            Read::Codestream => self.codestream_hole = true,
            Read::Jp2 => self.jp2_hole = true,
        }
        true
    }

    fn keep<T>(&mut self, block: Block) -> *const T {
        let at = block.at();
        self.blocks.push(block);
        at
    }
}

/// Whether and where a call reads an array of its parameters.
#[derive(Clone, Copy)]
enum Read {
    /// Not at all: the codestream's parameters do not name it.
    Never,
    /// In the codestream's parameters, which name it.
    Codestream,
    /// In the JP2 header's, which read each array they have.
    Jp2,
}

impl Read {
    /// An array of the codestream's parameters, read where `named`.
    fn codestream(named: bool) -> Self {
        if named { Read::Codestream } else { Read::Never }
    }
}

/// An array of `values`, NULL where there are none, and now and then NULL
/// where there are, which `read` says the call reads or not.
fn array_of<T>(held: &mut Held, p: &mut Pick, values: &[T], read: Read) -> *const T {
    if values.is_empty() || held.hole(p, read) {
        return null();
    }
    let block = versioned_array(p, values);
    held.keep(block)
}

/// One struct, at a size the caller claims.
fn one<T>(held: &mut Held, p: &mut Pick, value: &T) -> *const T {
    let block = versioned(p, value);
    held.keep(block)
}

/// Plain values from the input, NULL where there are none, and now and
/// then where there are, as `array_of` has them.
fn plain<T: Copy>(held: &mut Held, p: &mut Pick, values: &[T], read: Read) -> *const T {
    if values.is_empty() || held.hole(p, read) {
        return null();
    }
    let len = size_of_val(values);
    let block = Block::new(len);
    // SAFETY: the block holds `len` bytes, aligned for `T`.
    unsafe { ptr::copy_nonoverlapping(values.as_ptr().cast::<u8>(), block.ptr, len) };
    held.keep(block)
}

fn encode_params(p: &mut Pick, data: &[u8], held: &mut Held) -> pnj2k_encode_params {
    // SAFETY: as in `out`.
    let mut e: pnj2k_encode_params = unsafe { zeroed() };
    if p.int(0u8..=3) == 3 {
        let mut text = data[..data.len().min(p.int(0..=40))].to_vec();
        text.retain(|&b| b != 0);
        text.push(0);
        e.comment = held.keep(Block::of(&text));
    }
    e.flags = p.rarely(0..=31) << 16 | p.rarely(0..=31);
    e.content = p.rarely(1..=4);
    e.weighting = p.rarely(1..=5);
    e.pixels_per_degree = p.f64() as f32;
    e.resize_width = p.rarely(1..=40);
    e.resize_height = p.rarely(1..=40);
    e.rate = if p.bool() { p.f64() as f32 } else { 0.0 };
    e.quality_cap = if p.bool() { p.f64() as f32 } else { 0.0 };
    e.preset = p.rarely(1..=2);
    e.threads = p.rarely(1..=3);
    e.pool = pool_of(p);
    if p.bool() {
        let cs = codestream_params(p, held);
        e.codestream = one(held, p, &cs);
    }
    if p.int(0u8..=3) == 3 {
        let j = jp2_params(p, data, held);
        e.jp2 = one(held, p, &j);
    }
    e
}

fn codestream_params(p: &mut Pick, held: &mut Held) -> pnj2k_codestream_params {
    // SAFETY: as in `out`.
    let mut c: pnj2k_codestream_params = unsafe { zeroed() };
    c.fields = if p.int(0u8..=15) == 15 {
        p.int(0..=u64::MAX)
    } else {
        p.int(0..=(1 << 21) - 1)
    };
    let fields = c.fields;
    let named = |bit: u64| Read::codestream(fields & bit != 0);
    c.tile_width = p.rarely(1..=64);
    c.tile_height = p.rarely(1..=64);
    c.tile_parts = p.rarely(1..=4);
    c.tile_allocation = p.rarely(1..=3);
    c.levels = p.rarely(1..=34);
    c.colour_transform = p.rarely(1..=3);
    c.block_width = p.rarely(1..=128);
    c.block_height = p.rarely(1..=128);
    c.block_style = p.rarely(1..=127);
    c.progression = p.rarely(1..=6);
    c.quantisation_style = p.rarely(1..=4);
    c.guard_bits = p.rarely(1..=9);
    c.markers = p.rarely(1..=255);
    c.profile = p.rarely(1..=4);
    c.step = if p.bool() { p.f64() } else { 0.0 };
    // Pairs of exponents: `2 * precinct_count` bytes.
    let precincts: Vec<u8> = (0..2 * p.rarely(1usize..=4))
        .map(|_| p.int(0..=16))
        .collect();
    c.precincts = plain(held, p, &precincts, named(PNJ2K_CS_PRECINCTS));
    c.precinct_count = precincts.len() / 2;
    let changes: Vec<pnj2k_progression_change> = (0..p.rarely(1..=3))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut ch: pnj2k_progression_change = unsafe { zeroed() };
            ch.progression = p.int(0..=5);
            ch.resolution_start = p.int(0..=6);
            ch.resolution_end = p.int(0..=7);
            ch.component_start = p.int(0..=5);
            ch.component_end = p.int(0..=6);
            ch.layer_end = p.int(0..=6);
            ch
        })
        .collect();
    c.progression_changes = array_of(held, p, &changes, named(PNJ2K_CS_PROGRESSION_CHANGES));
    c.progression_change_count = changes.len();
    let layers: Vec<pnj2k_layer> = (0..p.rarely(1..=5))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut l: pnj2k_layer = unsafe { zeroed() };
            l.kind = p.int(0..=4);
            l.value = p.f64();
            l.reserved = u32::from(p.int(0u8..=31) == 31);
            l
        })
        .collect();
    c.layers = array_of(held, p, &layers, named(PNJ2K_CS_LAYERS));
    c.layer_count = layers.len();
    let components: Vec<pnj2k_component_params> = (0..p.rarely(1..=3))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut k: pnj2k_component_params = unsafe { zeroed() };
            k.fields = p.int(0..=63);
            k.component = p.int(0..=5);
            k.levels = p.int(0..=8);
            k.reversible = p.int(0..=2);
            k.block_width = 1 << p.int(1..=7);
            k.block_height = 1 << p.int(1..=7);
            k.block_style = p.int(0..=127);
            k.quantisation_style = p.int(0..=3);
            k.guard_bits = p.int(0..=8);
            k.step = p.f64();
            let own: Vec<u8> = (0..2 * p.int(0usize..=2)).map(|_| p.int(0..=16)).collect();
            // Read where the codestream's parameters name their components
            // and the component its precincts.
            let read = match named(PNJ2K_CS_COMPONENTS) {
                Read::Codestream if k.fields & PNJ2K_COMP_PRECINCTS == 0 => Read::Never,
                read => read,
            };
            k.precincts = plain(held, p, &own, read);
            k.precinct_count = own.len() / 2;
            k
        })
        .collect();
    c.components = array_of(held, p, &components, named(PNJ2K_CS_COMPONENTS));
    c.component_count = components.len();
    if p.int(0u8..=3) == 3 {
        let read = named(PNJ2K_CS_ROI);
        // SAFETY: as in `out`.
        let mut roi: pnj2k_roi = unsafe { zeroed() };
        let rects: Vec<u32> = (0..4 * p.int(0usize..=2)).map(|_| p.int(0..=80)).collect();
        roi.rects = plain(held, p, &rects, read);
        roi.rect_count = rects.len() / 4;
        if p.bool() {
            roi.mask_width = p.int(1..=48);
            roi.mask_height = p.int(1..=48);
            let mask = p.bytes((roi.mask_width * roi.mask_height) as usize);
            roi.mask = plain(held, p, &mask, read);
        }
        let comps: Vec<u16> = (0..p.int(0..=3)).map(|_| p.int(0..=5)).collect();
        roi.components = plain(held, p, &comps, read);
        roi.component_count = comps.len();
        c.roi = one(held, p, &roi);
    }
    // `roi`, which has no count, is refused NULL where its bit names it.
    if c.roi.is_null() && fields & PNJ2K_CS_ROI != 0 {
        held.codestream_hole = true;
    }
    let comments: Vec<pnj2k_comment> = (0..p.rarely(1..=2))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut m: pnj2k_comment = unsafe { zeroed() };
            let n = p.int(0..=16);
            let bytes = p.bytes(n);
            m.data = plain(held, p, &bytes, named(PNJ2K_CS_COMMENTS));
            m.len = bytes.len();
            m.registration = p.int(0..=2);
            m
        })
        .collect();
    c.comments = array_of(held, p, &comments, named(PNJ2K_CS_COMMENTS));
    c.comment_count = comments.len();
    let registration: Vec<u16> = (0..2 * p.rarely(1usize..=5))
        .map(|_| p.int(0..=u16::MAX))
        .collect();
    c.registration = plain(held, p, &registration, named(PNJ2K_CS_REGISTRATION));
    c.registration_count = registration.len() / 2;
    c.ht_sets = p.rarely(1..=2);
    c.drop_opaque_alpha = p.int(0..=2);
    c.weighting_strength = f64::from(p.int(0u8..=40)) / 32.0;
    c.alpha_weight = f64::from(p.int(0u16..=700)) / 10.0;
    c
}

fn jp2_params(p: &mut Pick, data: &[u8], held: &mut Held) -> pnj2k_jp2_params {
    // SAFETY: as in `out`.
    let mut j: pnj2k_jp2_params = unsafe { zeroed() };
    j.flags = p.rarely(1..=15);
    j.enumerated = p.rarely(1..=20);
    if p.int(0u8..=3) == 3 {
        let icc = &data[..data.len().min(p.int(0..=512))];
        j.icc = plain(held, p, icc, Read::Jp2);
        j.icc_len = icc.len();
    }
    if p.int(0u8..=3) == 3 {
        let columns: Vec<u8> = (0..p.int(1..=3)).map(|_| p.int(0..=255)).collect();
        let values: Vec<i64> = (0..columns.len() * p.int(0..=8))
            .map(|_| p.int(-300..=300))
            .collect();
        j.palette_columns = plain(held, p, &columns, Read::Jp2);
        j.palette_column_count = columns.len();
        j.palette_values = plain(held, p, &values, Read::Jp2);
        j.palette_value_count = values.len();
    }
    let mapping: Vec<pnj2k_channel_mapping> = (0..p.rarely(1..=4))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut m: pnj2k_channel_mapping = unsafe { zeroed() };
            m.component = p.int(0..=5);
            m.palette_column = p.int(-1..=3);
            m
        })
        .collect();
    j.mapping = array_of(held, p, &mapping, Read::Jp2);
    j.mapping_count = mapping.len();
    let channels: Vec<pnj2k_channel_definition> = (0..p.rarely(1..=5))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut d: pnj2k_channel_definition = unsafe { zeroed() };
            d.channel = p.int(0..=5);
            d.kind = [0, 1, 2, 3, 65535][usize::from(p.int(0u8..=4))];
            d.association = [0, 1, 2, 3, 65535][usize::from(p.int(0u8..=4))];
            d
        })
        .collect();
    j.channels = array_of(held, p, &channels, Read::Jp2);
    j.channel_count = channels.len();
    for resolution in [&mut j.capture_resolution, &mut j.display_resolution] {
        if p.int(0u8..=3) == 3 {
            // SAFETY: as in `out`.
            let mut r: pnj2k_resolution = unsafe { zeroed() };
            r.vertical_numerator = p.int(0..=u32::MAX);
            r.vertical_denominator = p.int(0..=u32::MAX);
            r.vertical_exponent = p.int(-130..=130);
            r.horizontal_numerator = p.int(0..=u32::MAX);
            r.horizontal_denominator = p.int(0..=u32::MAX);
            r.horizontal_exponent = p.int(-130..=130);
            *resolution = one(held, p, &r);
        }
    }
    j
}

/// Whether `params`, the encode's parameters if any, reach `end` bytes in,
/// where a pointer they hold ends: an older header's shorter struct leaves
/// the codestream's and the JP2 header's NULL.
fn reaches(params: &Option<Block>, end: usize) -> bool {
    params.as_ref().is_some_and(|b| b.len >= end)
}

/// Encodes into a buffer and, where that works, decodes the buffer back
/// and gives it back. `source` is the struct `call` passes as the image,
/// which holds a NULL pointer with a count where `image_hole` is set.
fn encode_into(
    p: &mut Pick,
    call: impl FnOnce(*mut pnj2k_encoder, *const pnj2k_encode_params, *mut pnj2k_buffer) -> pnj2k_status,
    source: &Block,
    image_hole: bool,
    data: &[u8],
) {
    let alloc = allocator(p);
    // SAFETY: NULL or an allocator struct of the size it claims.
    let enc = unsafe { pnj2k_encoder_new(ptr_of(&alloc)) };
    made_with(!enc.is_null(), &alloc);
    if enc.is_null() {
        return;
    }
    let mut held = Held::default();
    let params = p
        .bool()
        .then(|| encode_params(p, data, &mut held))
        .map(|e| versioned(p, &e));
    let buf = cleared::<pnj2k_buffer>(p);
    let before = buf.bytes().to_vec();
    let s = encoded(enc, call(enc, ptr_of(&params), buf.at()));
    let mut structs = vec![source, &buf];
    structs.extend(&params);
    // The parameters are read whole before the request is weighed, and so
    // before the image.
    let end = |field: usize| field + size_of::<*const c_void>();
    let params_hole = (held.codestream_hole
        && reaches(&params, end(offset_of!(pnj2k_encode_params, codestream))))
        || (held.jp2_hole && reaches(&params, end(offset_of!(pnj2k_encode_params, jp2))));
    let s = holed(holed(s, params_hole, false), image_hole, params.is_some());
    if filled::<pnj2k_buffer>(refused(s, &structs), &buf, &before) == PNJ2K_OK {
        let bytes = read_back::<pnj2k_buffer>(&buf);
        // SAFETY: a decoder with the library's allocator, the buffer's
        // bytes, and an image for the library to allocate.
        unsafe {
            let dec = pnj2k_decoder_new(null());
            let parse_value = parse_params(p);
            let parse = versioned(p, &parse_value);
            let params_value = decode_params(p, parse.at(), null());
            let params = versioned(p, &params_value);
            let (img, _pixels) = image(p, None);
            let before = img.bytes().to_vec();
            let s = pnj2k_decode(dec, bytes.data, bytes.len, params.at(), img.at());
            let s = refused(said(dec, s), &[&params, &img]);
            if filled::<pnj2k_image>(s, &img, &before) == PNJ2K_OK {
                free_image(&img);
            }
            pnj2k_decoder_free(dec);
            pnj2k_buffer_free(buf.at());
        }
    }
    // SAFETY: valid encoder.
    text(unsafe { pnj2k_encoder_last_error(enc) });
    drop(held);
    // SAFETY: the encoder made above, freed once.
    unsafe { pnj2k_encoder_free(enc) };
}

fn encode(p: &mut Pick, data: &[u8]) {
    let width: u32 = p.int(1..=48) - p.rarely(1..=1);
    let height: u32 = p.int(1..=48) - p.rarely(1..=1);
    let channels: u32 = p.int(1..=5) + p.rarely(1..=12);
    let bits: u32 = if p.bool() {
        p.int(9..=16)
    } else {
        p.rarely(1..=40)
    };
    let sample = if bits > 8 { 2 } else { 1 };
    let row = width as usize * channels as usize * sample;
    let stride = match p.int(0u8..=7) {
        0..=4 => 0,
        5 => row + p.int(1..=16),
        6 => row,
        _ => row.saturating_sub(1),
    };
    let rows = height.saturating_sub(1) as usize;
    let need = if stride == 0 {
        row * height as usize
    } else {
        stride * rows + row
    };
    let len = match p.int(0u8..=7) {
        0..=5 => need,
        6 => need + p.int(1..=16),
        _ => need.saturating_sub(1),
    };
    let pixels = Block::cycled(data, len);
    // Now and then no pixels for a size that holds some.
    let hole = len > 0 && p.int(0u8..=31) == 31;
    // SAFETY: as in `out`.
    let mut src: pnj2k_source = unsafe { zeroed() };
    src.pixels = if hole { null() } else { pixels.at() };
    src.size = len;
    src.stride = stride;
    src.width = width;
    src.height = height;
    src.channels = channels;
    src.bits = bits;
    let src = versioned(p, &src);
    if p.int(0u8..=3) == 3 {
        let (img, _out) = image(p, None);
        let alloc = allocator(p);
        // SAFETY: NULL or an allocator struct of the size it claims; a
        // source, sizes and an image, each of the size it claims.
        unsafe {
            let enc = pnj2k_encoder_new(ptr_of(&alloc));
            made_with(!enc.is_null(), &alloc);
            if !enc.is_null() {
                let w = p.int(0..=64);
                let h = p.int(0..=64);
                let before = img.bytes().to_vec();
                let s = pnj2k_resize(enc, src.at(), w, h, p.int(0..=4), img.at());
                // A resize weighs the samples' bits before it reads them.
                let s = holed(encoded(enc, s), hole, !matches!(bits, 0 | 8));
                let s = refused(s, &[&src, &img]);
                if filled::<pnj2k_image>(s, &img, &before) == PNJ2K_OK {
                    free_image(&img);
                }
                pnj2k_encoder_free(enc);
            }
        }
        return;
    }
    // SAFETY: a valid encoder, source, params or NULL, and buffer.
    encode_into(
        p,
        |enc, params, buf| unsafe { pnj2k_encode(enc, src.at(), params, buf) },
        &src,
        hole,
        data,
    );
}

fn encode_components(p: &mut Pick, data: &[u8]) {
    let width: u32 = p.int(1..=40);
    let height: u32 = p.int(1..=40);
    let mut samples = Vec::new();
    let mut hole = false;
    let components: Vec<pnj2k_component_source> = (0..p.int(1..=4) + p.rarely(1..=2))
        .map(|_| {
            // SAFETY: as in `out`.
            let mut c: pnj2k_component_source = unsafe { zeroed() };
            // The integer types, and now and then the floating-point ones,
            // which are refused, or none.
            c.sample_type = p.int(0..=3) + p.rarely(1..=3);
            c.dx = p.rarely(1..=4);
            c.dy = p.rarely(1..=4);
            let (dx, dy) = (c.dx.max(1), c.dy.max(1));
            c.width = width.div_ceil(dx) + p.rarely(1..=1);
            c.height = height.div_ceil(dy) - p.rarely(1..=1).min(height.div_ceil(dy));
            c.precision = p.int(1..=16) + p.rarely(1..=24);
            c.is_signed = u32::from(p.bool());
            // A sample's bytes, so that the buffer ends where the last
            // row's last sample does: `uint8_t`, `uint16_t`, `int32_t`,
            // `int64_t`, `float` or `double`, and 8 for none of them.
            let size = match c.sample_type {
                0 => 1,
                1 => 2,
                2 | 4 => 4,
                _ => 8,
            };
            let row = c.width as usize * size;
            c.stride = match p.int(0u8..=5) {
                0..=3 => 0,
                4 => row + size * p.int(1..=4),
                _ => row + 1,
            };
            let rows = c.height.saturating_sub(1) as usize;
            let need = if c.stride == 0 {
                row * c.height as usize
            } else {
                c.stride * rows + row
            };
            let len = if p.int(0u8..=7) == 7 {
                need.saturating_sub(1)
            } else {
                need
            };
            let block = Block::cycled(data, len);
            // Now and then no samples for a size that holds one.
            let none = len >= size && p.int(0u8..=31) == 31;
            hole |= none;
            c.samples = if none { null() } else { block.at() };
            c.size = len;
            samples.push(block);
            c
        })
        .collect();
    let array = versioned_array(p, &components);
    // Now and then no components for a count of them.
    let none = p.int(0u8..=31) == 31;
    hole |= none;
    // SAFETY: as in `out`.
    let mut image: pnj2k_components = unsafe { zeroed() };
    image.width = width;
    image.height = height;
    image.components = if none { null() } else { array.at() };
    image.count = components.len();
    let image = versioned(p, &image);
    // SAFETY: a valid encoder, image, params or NULL, and buffer.
    encode_into(
        p,
        |enc, params, buf| unsafe { pnj2k_encode_components(enc, image.at(), params, buf) },
        &image,
        hole,
        data,
    );
    drop(samples);
}
