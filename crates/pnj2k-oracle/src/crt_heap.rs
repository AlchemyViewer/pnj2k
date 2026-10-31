//! Counts the C heap calls OpenJPEG makes.
//!
//! OpenJPEG is linked statically, so its calls to `malloc` and the rest
//! resolve within the executable. Defining them here takes them before the
//! C runtime's import library does; each counts the call and forwards to
//! the C runtime's own function in `ucrtbase.dll`, so every block is the C
//! runtime's whoever frees it. Rust's allocator on Windows calls `HeapAlloc`
//! directly, so nothing of Rust's passes through here.

use std::ffi::{CStr, c_char, c_void};
use std::mem;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::HeapUse;

static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static ZEROED: AtomicU64 = AtomicU64::new(0);

static MALLOC: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CALLOC: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REALLOC: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static FREE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ALIGNED_MALLOC: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ALIGNED_REALLOC: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ALIGNED_FREE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

const fn wide<const N: usize>(text: &[u8; N]) -> [u16; N] {
    let mut out = [0u16; N];
    let mut i = 0;
    while i < N {
        out[i] = text[i] as u16;
        i += 1;
    }
    out
}

const UCRTBASE: [u16; 13] = wide(b"ucrtbase.dll\0");

unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// The C heap calls counted since the process began.
pub(crate) fn usage() -> HeapUse {
    HeapUse {
        calls: CALLS.load(Ordering::Relaxed),
        bytes: BYTES.load(Ordering::Relaxed),
        zeroed: ZEROED.load(Ordering::Relaxed),
    }
}

fn count(bytes: usize, zeroed: usize) {
    CALLS.fetch_add(1, Ordering::Relaxed);
    BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    ZEROED.fetch_add(zeroed as u64, Ordering::Relaxed);
}

/// The C runtime's own `name`, looked up once. Neither lookup allocates, so
/// this is safe to reach from inside an allocation.
fn real(name: &CStr, slot: &AtomicPtr<c_void>) -> *mut c_void {
    let cached = slot.load(Ordering::Relaxed);
    if !cached.is_null() {
        return cached;
    }
    // SAFETY: UCRTBASE is NUL-terminated, and `name` is a NUL-terminated
    // export name; both calls only read them.
    let function = unsafe {
        let module = GetModuleHandleW(UCRTBASE.as_ptr());
        if module.is_null() {
            std::process::abort();
        }
        GetProcAddress(module, name.as_ptr())
    };
    if function.is_null() {
        std::process::abort();
    }
    slot.store(function, Ordering::Relaxed);
    function
}

type Malloc = unsafe extern "C" fn(usize) -> *mut c_void;
type Calloc = unsafe extern "C" fn(usize, usize) -> *mut c_void;
type Realloc = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type AlignedMalloc = unsafe extern "C" fn(usize, usize) -> *mut c_void;
type AlignedRealloc = unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void;

#[unsafe(no_mangle)]
unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    count(size, 0);
    // SAFETY: ucrtbase's malloc has this signature, and the caller's
    // contract is passed on unchanged.
    unsafe { mem::transmute::<*mut c_void, Malloc>(real(c"malloc", &MALLOC))(size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn calloc(count_: usize, size: usize) -> *mut c_void {
    let bytes = count_.saturating_mul(size);
    count(bytes, bytes);
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, Calloc>(real(c"calloc", &CALLOC))(count_, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn realloc(block: *mut c_void, size: usize) -> *mut c_void {
    count(size, 0);
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, Realloc>(real(c"realloc", &REALLOC))(block, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn free(block: *mut c_void) {
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, Free>(real(c"free", &FREE))(block) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _aligned_malloc(size: usize, alignment: usize) -> *mut c_void {
    count(size, 0);
    let f = real(c"_aligned_malloc", &ALIGNED_MALLOC);
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, AlignedMalloc>(f)(size, alignment) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _aligned_realloc(
    block: *mut c_void,
    size: usize,
    alignment: usize,
) -> *mut c_void {
    count(size, 0);
    let f = real(c"_aligned_realloc", &ALIGNED_REALLOC);
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, AlignedRealloc>(f)(block, size, alignment) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _aligned_free(block: *mut c_void) {
    // SAFETY: as for malloc.
    unsafe { mem::transmute::<*mut c_void, Free>(real(c"_aligned_free", &ALIGNED_FREE))(block) }
}
