//! The boundary: the caller's structs read and written by their
//! `struct_size`, slices of its memory, its allocator, failures as statuses
//! and messages, and panics caught.

use std::alloc::Layout;
use std::any::Any;
use std::ffi::{CStr, CString, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::{ptr, slice};

use crate::types::{
    PNJ2K_ALIGNMENT, PNJ2K_BUFFER_TOO_SMALL, PNJ2K_CANCELLED, PNJ2K_DATA_MISMATCH, PNJ2K_INTERNAL,
    PNJ2K_INVALID_ARGUMENT, PNJ2K_INVALID_DATA, PNJ2K_INVALID_IMAGE, PNJ2K_INVALID_REQUEST,
    PNJ2K_LIMIT_EXCEEDED, PNJ2K_NOT_JPEG2000, PNJ2K_OK, PNJ2K_OUT_OF_MEMORY, PNJ2K_STRICT,
    PNJ2K_TRUNCATED, PNJ2K_UNSUPPORTED, pnj2k_allocator, pnj2k_buffer, pnj2k_channel_definition,
    pnj2k_channel_mapping, pnj2k_codestream_params, pnj2k_comment, pnj2k_component,
    pnj2k_component_params, pnj2k_component_source, pnj2k_components, pnj2k_decode_params,
    pnj2k_encode_params, pnj2k_free_fn, pnj2k_image, pnj2k_info, pnj2k_jp2_params, pnj2k_layer,
    pnj2k_parse_params, pnj2k_plane, pnj2k_progression_change, pnj2k_reach, pnj2k_resolution,
    pnj2k_roi, pnj2k_source, pnj2k_status, pnj2k_transcode_params, pnj2k_transcode_report,
    pnj2k_warning,
};

/// Why a call failed.
#[derive(Debug)]
pub(crate) enum Fail {
    /// The codec refused.
    Codec(pnj2k::Error),
    /// An argument is wrong.
    Argument(String),
    /// The request cannot be met.
    Request(String),
    /// What the caller handed in is no image the encoder or a resize can
    /// take.
    Image(String),
    /// The caller's buffer is too small.
    TooSmall(String),
    /// The caller's allocator returned NULL for this many bytes.
    OutOfMemory(usize),
    /// A panic, with its message.
    Panic(String),
}

impl Fail {
    pub(crate) fn status(&self) -> pnj2k_status {
        use pnj2k::Error as E;
        match self {
            Fail::Codec(e) => match e {
                E::NotJpeg2000 => PNJ2K_NOT_JPEG2000,
                E::Truncated => PNJ2K_TRUNCATED,
                E::Invalid { .. } => PNJ2K_INVALID_DATA,
                E::Unsupported(_) => PNJ2K_UNSUPPORTED,
                E::LimitExceeded { .. } => PNJ2K_LIMIT_EXCEEDED,
                E::InvalidRequest(_) | E::InvalidParameter(_) => PNJ2K_INVALID_REQUEST,
                E::InvalidImage(_) => PNJ2K_INVALID_IMAGE,
                E::OutOfMemory => PNJ2K_OUT_OF_MEMORY,
                E::DataMismatch => PNJ2K_DATA_MISMATCH,
                E::Strict(_) => PNJ2K_STRICT,
                E::Cancelled => PNJ2K_CANCELLED,
                // An error this version of the API does not name.
                _ => PNJ2K_INTERNAL,
            },
            Fail::Argument(_) => PNJ2K_INVALID_ARGUMENT,
            Fail::Request(_) => PNJ2K_INVALID_REQUEST,
            Fail::Image(_) => PNJ2K_INVALID_IMAGE,
            Fail::TooSmall(_) => PNJ2K_BUFFER_TOO_SMALL,
            Fail::OutOfMemory(_) => PNJ2K_OUT_OF_MEMORY,
            Fail::Panic(_) => PNJ2K_INTERNAL,
        }
    }

    /// The message a decoder or an encoder keeps: what was wrong, which a
    /// program prints after `pnj2k_status_message`'s description of the
    /// status, so that it does not say the status again.
    ///
    /// A codec error whose text opens with its status, an invalid request,
    /// an unsupported codestream or strict mode's refusal, gives the rest
    /// of it; `pnj2k::Error`'s own text keeps the prefix for Rust callers.
    /// One whose text is its status's description and no more (not JPEG
    /// 2000, truncated, data mismatch, cancelled) gives it whole, as a
    /// failure's message is never empty.
    pub(crate) fn message(&self) -> String {
        use pnj2k::Error as E;
        match self {
            Fail::Codec(E::InvalidRequest(m) | E::Unsupported(m)) => (*m).to_owned(),
            Fail::Codec(E::InvalidImage(m))
            | Fail::Argument(m)
            | Fail::Request(m)
            | Fail::Image(m)
            | Fail::TooSmall(m) => m.clone(),
            Fail::Codec(E::Strict(w)) => w.to_string(),
            Fail::Codec(e) => e.to_string(),
            Fail::OutOfMemory(n) => format!("the allocator returned NULL for {n} bytes"),
            Fail::Panic(m) => format!("internal error (please report it): {m}"),
        }
    }
}

impl From<pnj2k::Error> for Fail {
    fn from(e: pnj2k::Error) -> Self {
        Fail::Codec(e)
    }
}

/// An `Fail::Argument`.
pub(crate) fn arg(message: impl Into<String>) -> Fail {
    Fail::Argument(message.into())
}

/// The largest `struct_size` taken: far past any struct a later header
/// could declare, and a bound on what a wrong one makes this library read.
const MAX_STRUCT_SIZE: usize = 4096;

/// A struct that opens with `struct_size`.
pub(crate) trait Versioned: Copy {
    /// The C name, for messages.
    const NAME: &'static str;
    /// The smallest `struct_size` taken: the struct's size in the first ABI
    /// that had it, written out, so that a field added later does not raise
    /// it and refuse the structs of programs built before.
    const MIN_SIZE: usize;
}

/// A versioned struct the caller fills in, read by `read_in`.
///
/// # Safety
///
/// Every bit pattern of the struct's bytes, all zeros included, is a valid
/// value of it: it holds only integers, raw pointers and nullable function
/// pointers.
pub(crate) unsafe trait Plain: Versioned {
    /// Whether the struct's reserved fields, if it has any, are zero.
    fn reserved_zero(&self) -> bool {
        true
    }
}

macro_rules! versioned {
    ($($t:ident => $min:literal),* $(,)?) => {
        $(impl Versioned for $t {
            const NAME: &'static str = stringify!($t);
            const MIN_SIZE: usize = $min;
        }
        const _: () = assert!(
            size_of::<$t>() >= $t::MIN_SIZE && $t::MIN_SIZE % align_of::<$t>() == 0
        );)*
    };
}

// Each struct's size in the first ABI that had it (2 or 3), the smallest
// `struct_size` it takes.
versioned!(
    pnj2k_allocator => 32,
    pnj2k_parse_params => 64,
    pnj2k_decode_params => 72,
    pnj2k_info => 80,
    pnj2k_image => 72,
    pnj2k_reach => 80,
    pnj2k_warning => 40,
    pnj2k_plane => 56,
    pnj2k_comment => 32,
    pnj2k_component => 24,
    pnj2k_encode_params => 48,
    pnj2k_source => 48,
    pnj2k_buffer => 48,
    pnj2k_layer => 24,
    pnj2k_progression_change => 32,
    pnj2k_component_params => 72,
    pnj2k_roi => 56,
    pnj2k_codestream_params => 192,
    pnj2k_channel_mapping => 16,
    pnj2k_channel_definition => 24,
    pnj2k_resolution => 32,
    pnj2k_jp2_params => 112,
    pnj2k_component_source => 64,
    pnj2k_components => 40,
    pnj2k_transcode_params => 32,
    pnj2k_transcode_report => 64,
);

// SAFETY: two nullable function pointers, a raw pointer and an integer.
unsafe impl Plain for pnj2k_allocator {}
// SAFETY: integers.
unsafe impl Plain for pnj2k_parse_params {}
// SAFETY: raw pointers and integers.
unsafe impl Plain for pnj2k_decode_params {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: raw pointers, integers and a nullable function pointer.
unsafe impl Plain for pnj2k_image {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: raw pointers, integers and floats.
unsafe impl Plain for pnj2k_encode_params {}
// SAFETY: a raw pointer and integers.
unsafe impl Plain for pnj2k_source {}
// SAFETY: a raw pointer and integers.
unsafe impl Plain for pnj2k_comment {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: integers and a float.
unsafe impl Plain for pnj2k_layer {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: integers.
unsafe impl Plain for pnj2k_progression_change {}
// SAFETY: integers, a float and a raw pointer.
unsafe impl Plain for pnj2k_component_params {}
// SAFETY: raw pointers and integers.
unsafe impl Plain for pnj2k_roi {}
// SAFETY: raw pointers, integers and floats.
unsafe impl Plain for pnj2k_codestream_params {}
// SAFETY: integers.
unsafe impl Plain for pnj2k_channel_mapping {}
// SAFETY: integers.
unsafe impl Plain for pnj2k_channel_definition {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: integers.
unsafe impl Plain for pnj2k_resolution {}
// SAFETY: raw pointers and integers.
unsafe impl Plain for pnj2k_jp2_params {}
// SAFETY: a raw pointer and integers.
unsafe impl Plain for pnj2k_component_source {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: a raw pointer and integers.
unsafe impl Plain for pnj2k_components {}
// SAFETY: raw pointers, integers and a nullable function pointer.
unsafe impl Plain for pnj2k_buffer {}
// SAFETY: integers and a raw pointer.
unsafe impl Plain for pnj2k_transcode_params {
    fn reserved_zero(&self) -> bool {
        self.reserved == 0
    }
}
// SAFETY: integers.
unsafe impl Plain for pnj2k_transcode_report {}

/// The caller's `struct_size` for the struct at `ptr`, checked: a size some
/// header declares, which is a multiple of the struct's alignment. One that
/// is not would end the struct inside a field, which the library would read
/// in part.
///
/// # Safety
///
/// `ptr` is NULL or points to a readable `size_t`.
unsafe fn caller_size<T: Versioned>(ptr: *const T) -> Result<usize, Fail> {
    if ptr.is_null() {
        return Err(arg(format!("the {} pointer is NULL", T::NAME)));
    }
    // SAFETY: as this function's contract; nothing promises the caller's
    // struct is aligned, so the read is unaligned.
    let size = unsafe { ptr.cast::<usize>().read_unaligned() };
    if !(T::MIN_SIZE..=MAX_STRUCT_SIZE).contains(&size) {
        return Err(arg(format!(
            "{name}.struct_size is {size}, not a sizeof({name}) this library takes: {} to \
             {MAX_STRUCT_SIZE}, and {} in its own header",
            T::MIN_SIZE,
            size_of::<T>(),
            name = T::NAME,
        )));
    }
    if size % align_of::<T>() != 0 {
        return Err(arg(format!(
            "{}.struct_size is {size}, not a multiple of the struct's alignment ({})",
            T::NAME,
            align_of::<T>()
        )));
    }
    Ok(size)
}

/// Reads the struct the caller filled in at `ptr`, as `read_struct` does,
/// and refuses it where it sets a reserved field.
///
/// # Safety
///
/// As `read_struct`.
pub(crate) unsafe fn read_in<T: Plain>(ptr: *const T) -> Result<T, Fail> {
    // SAFETY: as this function's contract.
    let value = unsafe { read_struct(ptr) }?;
    if !value.reserved_zero() {
        return Err(arg(format!("{}.reserved is not zero", T::NAME)));
    }
    Ok(value)
}

/// Reads the `count` structs the caller filled in from `ptr`, as `read_in`
/// reads one, each `struct_size` bytes on from the one before: the first
/// one's, which every one must give.
///
/// # Safety
///
/// `ptr` is NULL where `count` is 0, and otherwise points to `count` structs
/// of the first one's `struct_size`, each opening with it.
pub(crate) unsafe fn read_array<T: Plain>(ptr: *const T, count: usize) -> Result<Vec<T>, Fail> {
    if count == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: as this function's contract.
    let size = unsafe { caller_size(ptr) }?;
    if count
        .checked_mul(size)
        .is_none_or(|n| n > isize::MAX as usize)
    {
        return Err(arg(format!(
            "{count} {} structs are larger than any buffer",
            T::NAME
        )));
    }
    let mut out = Vec::with_capacity(count.min(1024));
    for i in 0..count {
        // SAFETY: `i * size` lies inside the caller's array, which fits in
        // `isize::MAX` bytes, checked above.
        let at = unsafe { ptr.cast::<u8>().add(i * size) }.cast::<T>();
        // SAFETY: as this function's contract, `at` opens a struct.
        if unsafe { caller_size(at) }? != size {
            return Err(arg(format!(
                "{}[{i}].struct_size is not the first one's",
                T::NAME
            )));
        }
        // SAFETY: as this function's contract.
        out.push(unsafe { read_in(at) }?);
    }
    Ok(out)
}

/// The caller's array of `count` values at `ptr`, which `name` names in
/// messages; empty where `count` is 0, whatever `ptr` is.
///
/// # Safety
///
/// `ptr` is NULL or points to `count` readable values that nothing writes
/// during the call.
pub(crate) unsafe fn elements<'a, T: Copy>(
    ptr: *const T,
    count: usize,
    name: &str,
) -> Result<&'a [T], Fail> {
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(arg(format!("{name} is NULL but holds {count} values")));
    }
    if !ptr.is_aligned() {
        return Err(arg(format!("{name} is not aligned for its values")));
    }
    if count
        .checked_mul(size_of::<T>())
        .is_none_or(|n| n > isize::MAX as usize)
    {
        return Err(arg(format!("{name} holds more values than any buffer")));
    }
    // SAFETY: as this function's contract; `ptr` is aligned, checked above.
    Ok(unsafe { slice::from_raw_parts(ptr, count) })
}

/// Reads the caller's versioned struct at `ptr`. Copies the bytes shared
/// by the caller's struct and this library's version; fields missing from
/// an older caller's struct default to zero. Extra bytes from a newer
/// caller must all be zero, since this library cannot interpret them.
/// Use `read_in` to check known reserved fields as well.
///
/// # Safety
///
/// `ptr` is NULL or points to `struct_size` readable bytes that open with
/// `struct_size`.
pub(crate) unsafe fn read_struct<T: Plain>(ptr: *const T) -> Result<T, Fail> {
    // SAFETY: as this function's contract.
    let (value, size) = unsafe { read_shared(ptr) }?;
    let known = size_of::<T>();
    if size > known {
        // SAFETY: bytes `known..size` lie inside the caller's struct.
        let tail = unsafe { slice::from_raw_parts(ptr.cast::<u8>().add(known), size - known) };
        if tail.iter().any(|&b| b != 0) {
            return Err(arg(format!(
                "{} sets fields this version of the library does not have",
                T::NAME
            )));
        }
    }
    Ok(value)
}

/// Reads the caller's versioned struct at `ptr` as `read_struct` does,
/// whatever its bytes past this library's version hold. A call that frees
/// reads the struct so: the fields it needs are ones it knows, and a
/// struct it refused would keep its memory.
///
/// # Safety
///
/// As `read_struct`.
pub(crate) unsafe fn read_known<T: Plain>(ptr: *const T) -> Result<T, Fail> {
    // SAFETY: as this function's contract.
    unsafe { read_shared(ptr) }.map(|(value, _)| value)
}

/// The bytes the caller's struct at `ptr` shares with this library's
/// version, the rest of the value zero, and the caller's `struct_size`.
///
/// # Safety
///
/// As `read_struct`.
unsafe fn read_shared<T: Plain>(ptr: *const T) -> Result<(T, usize), Fail> {
    // SAFETY: as this function's contract.
    let size = unsafe { caller_size(ptr) }?;
    // SAFETY: `T: Plain`, so all zeros are a value of it.
    let mut value: T = unsafe { std::mem::zeroed() };
    // SAFETY: the caller's struct holds `size` readable bytes and `value`
    // holds `size_of::<T>()`; the copy takes the fewer, and the two do not
    // overlap. Any bytes are a value of a `Plain` struct.
    unsafe {
        ptr::copy_nonoverlapping(
            ptr.cast::<u8>(),
            (&raw mut value).cast::<u8>(),
            size.min(size_of::<T>()),
        );
    };
    Ok((value, size))
}

/// Writes `value` into the caller's struct at `ptr` but for its
/// `struct_size`, which keeps the caller's value: as many bytes as the
/// caller's struct holds, any it holds past `value` zeroed.
///
/// # Safety
///
/// `ptr` is NULL or points to `struct_size` writable bytes that open with
/// `struct_size`.
pub(crate) unsafe fn write_out<T: Versioned>(ptr: *mut T, value: &T) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    let size = unsafe { write_shared(ptr, value) }?;
    let known = size_of::<T>();
    if size > known {
        // SAFETY: bytes `known..size` lie inside the caller's struct.
        unsafe { ptr::write_bytes(ptr.cast::<u8>().add(known), 0, size - known) };
    }
    Ok(())
}

/// Writes `value` into the caller's struct at `ptr` as `write_out` does,
/// leaving any bytes the caller's holds past `value` as they are: what a
/// call that frees writes, having read the struct with `read_known`.
///
/// # Safety
///
/// As `write_out`.
pub(crate) unsafe fn write_known<T: Versioned>(ptr: *mut T, value: &T) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    unsafe { write_shared(ptr, value) }.map(drop)
}

/// Writes the bytes of `value` that the caller's struct at `ptr` shares
/// with it, but for the leading `struct_size`, and gives that size.
///
/// # Safety
///
/// As `write_out`.
unsafe fn write_shared<T: Versioned>(ptr: *mut T, value: &T) -> Result<usize, Fail> {
    // SAFETY: as this function's contract.
    let size = unsafe { caller_size(ptr) }?;
    let head = size_of::<usize>();
    // SAFETY: the caller's struct holds `size` writable bytes and `value`
    // holds `size_of::<T>()`; the copy takes the fewer but the leading
    // `size_t`, an untyped copy that may include padding, and the two do
    // not overlap.
    unsafe {
        ptr::copy_nonoverlapping(
            std::ptr::from_ref::<T>(value).cast::<u8>().add(head),
            ptr.cast::<u8>().add(head),
            size.min(size_of::<T>()) - head,
        );
    };
    Ok(size)
}

/// Which side of a call a buffer of pixels is on, which decides the status
/// of rows that do not fit it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    /// The caller's pixels the call reads: rows that do not fit are an
    /// image the call cannot take, `PNJ2K_INVALID_IMAGE`.
    Source,
    /// The caller's buffer the call writes: rows that do not fit it are
    /// `PNJ2K_BUFFER_TOO_SMALL`.
    Output,
}

/// The rows of an image in a buffer: how long each is, how far apart, and
/// how many bytes they take together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rows {
    /// The bytes of one row's pixels.
    pub(crate) row: usize,
    /// Bytes from one row to the next.
    pub(crate) stride: usize,
    /// The bytes the rows take, `stride * (height - 1) + row`; 0 for no
    /// rows.
    pub(crate) needed: usize,
}

impl Rows {
    /// The rows of an image `width` pixels of `pixel` bytes wide and
    /// `height` high, `stride` bytes apart, or packed where `stride` is 0.
    /// Every product and sum is checked, and no buffer is larger than
    /// `isize::MAX`.
    ///
    /// Fails with `PNJ2K_INVALID_ARGUMENT` for a stride whose rows run
    /// past any buffer, with `side`'s status for a stride shorter than a
    /// row, and for rows too long for memory with `PNJ2K_INVALID_IMAGE` of a
    /// source and `PNJ2K_INVALID_REQUEST` of an output.
    pub(crate) fn new(
        width: u32,
        pixel: usize,
        height: u32,
        stride: usize,
        side: Side,
    ) -> Result<Self, Fail> {
        let fits = |n: &usize| isize::try_from(*n).is_ok();
        let too_large = |message: String| match side {
            Side::Source => Fail::Image(message),
            Side::Output => Fail::Request(message),
        };
        let row = (width as usize)
            .checked_mul(pixel)
            .filter(fits)
            .ok_or_else(|| {
                too_large(format!(
                    "rows of {width} pixels of {pixel} bytes are larger than memory"
                ))
            })?;
        let packed = stride == 0;
        let stride = if packed { row } else { stride };
        if stride < row {
            let message = format!("the stride is {stride} bytes, shorter than a row of {row}");
            return Err(match side {
                Side::Source => Fail::Image(message),
                Side::Output => Fail::TooSmall(message),
            });
        }
        let needed = match height {
            0 => 0,
            h => (h as usize - 1)
                .checked_mul(stride)
                .and_then(|n| n.checked_add(row))
                .filter(fits)
                .ok_or_else(|| {
                    if packed {
                        too_large(format!("{h} rows of {row} bytes are larger than memory"))
                    } else {
                        arg(format!(
                            "the stride is {stride} bytes: {h} rows that far apart are larger \
                             than memory"
                        ))
                    }
                })?,
        };
        Ok(Self {
            row,
            stride,
            needed,
        })
    }
}

/// Whether the `a_len` bytes at `a` and the `b_len` bytes at `b` share any;
/// ranges that would pass the end of memory end there, and one of no bytes
/// shares none, wherever it lies.
pub(crate) fn overlap(a: *const u8, a_len: usize, b: *const u8, b_len: usize) -> bool {
    let (a, b) = (a as usize, b as usize);
    a_len != 0 && b_len != 0 && a < b.saturating_add(b_len) && b < a.saturating_add(a_len)
}

/// Sets `*out` to NULL, where `out` is not NULL, so that a call that hands
/// back an object leaves NULL there on every failure, a NULL decoder's
/// included.
///
/// # Safety
///
/// `out` is NULL or points to a writable pointer.
pub(crate) unsafe fn clear_out<T>(out: *mut *mut T) {
    if !out.is_null() {
        // SAFETY: as this function's contract.
        unsafe { out.write(ptr::null_mut()) };
    }
}

/// The `len` bytes at `data`, which may be NULL where `len` is 0.
///
/// # Safety
///
/// Where `len` is not 0 and `data` is not NULL, `data` points to `len`
/// readable bytes that nothing writes while the slice lives.
pub(crate) unsafe fn bytes<'a>(data: *const u8, len: usize) -> Result<&'a [u8], Fail> {
    if len == 0 {
        return Ok(&[]);
    }
    if data.is_null() {
        return Err(arg(format!("data is NULL but len is {len}")));
    }
    if len > isize::MAX as usize {
        return Err(arg(format!("len is {len}, larger than any buffer")));
    }
    // SAFETY: as this function's contract.
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

/// Where a decoder takes the memory it hands to the caller.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Allocator {
    alloc: unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void, *mut c_void, usize, usize),
    user: *mut c_void,
    /// Whether the caller gave it, rather than the system's.
    pub(crate) custom: bool,
}

impl Allocator {
    /// The global allocator.
    pub(crate) const SYSTEM: Self = Self {
        alloc: system_alloc,
        free: system_free,
        user: ptr::null_mut(),
        custom: false,
    };

    /// The caller's allocator, or the system's where `alloc` is NULL.
    ///
    /// # Safety
    ///
    /// As `read_in`; the functions it names follow
    /// `pnj2k_allocator`'s contract.
    pub(crate) unsafe fn from_caller(alloc: *const pnj2k_allocator) -> Result<Self, Fail> {
        if alloc.is_null() {
            return Ok(Self::SYSTEM);
        }
        // SAFETY: as this function's contract.
        let a = unsafe { read_in(alloc) }?;
        match (a.allocate, a.deallocate) {
            (Some(alloc), Some(free)) => Ok(Self {
                alloc,
                free,
                user: a.user,
                custom: true,
            }),
            _ => Err(arg("pnj2k_allocator needs both allocate and deallocate")),
        }
    }

    /// `size` bytes, not 0, aligned to `PNJ2K_ALIGNMENT`.
    ///
    /// Memory an allocator returns off the alignment, against its contract,
    /// is given back and refused, before anything forms a slice of wider
    /// values there or hands it out as aligned.
    pub(crate) fn alloc(&self, size: usize) -> Result<*mut u8, Fail> {
        debug_assert!(
            size > 0,
            "an allocation of no bytes, which the allocator is never asked for"
        );
        // SAFETY: the allocator's contract: `alloc` takes any size and a
        // power-of-two alignment, and returns NULL or that much memory.
        let p = unsafe { (self.alloc)(self.user, size, PNJ2K_ALIGNMENT) };
        if p.is_null() {
            return Err(Fail::OutOfMemory(size));
        }
        if !p.addr().is_multiple_of(PNJ2K_ALIGNMENT) {
            // SAFETY: `alloc` returned `p` for `size` bytes just now, and it
            // is not used again.
            unsafe { self.free(p.cast(), size) };
            return Err(arg(format!(
                "the allocator returned memory not aligned to {PNJ2K_ALIGNMENT}"
            )));
        }
        Ok(p.cast())
    }

    /// Frees what `alloc` returned for `size` bytes.
    ///
    /// # Safety
    ///
    /// `ptr` came from this allocator's `alloc(size)` and is not used again.
    pub(crate) unsafe fn free(&self, ptr: *mut u8, size: usize) {
        // SAFETY: as this function's contract.
        unsafe { (self.free)(self.user, ptr.cast(), size, PNJ2K_ALIGNMENT) }
    }

    /// The function and value that free this allocator's memory.
    pub(crate) fn release(&self) -> (pnj2k_free_fn, *mut c_void) {
        (Some(self.free), self.user)
    }
}

/// Memory from an [`Allocator`] that nothing owns yet. Dropped, it frees
/// the memory, so that a call which fails, or panics, before handing the
/// memory to its caller does not leak it; [`keep`](Self::keep) hands it
/// over.
pub(crate) struct Unowned {
    alloc: Allocator,
    ptr: *mut u8,
    size: usize,
}

impl Unowned {
    /// `size` bytes, not 0, from `alloc`.
    pub(crate) fn new(alloc: Allocator, size: usize) -> Result<Self, Fail> {
        let ptr = alloc.alloc(size)?;
        Ok(Self { alloc, ptr, size })
    }

    /// The memory's first byte.
    pub(crate) fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// The memory, now its caller's to free.
    pub(crate) fn keep(self) -> *mut u8 {
        let ptr = self.ptr;
        std::mem::forget(self);
        ptr
    }
}

impl Drop for Unowned {
    fn drop(&mut self) {
        // SAFETY: `new` took `ptr` from `alloc` for `size` bytes, and
        // nothing has been given it since: `keep` forgets the guard.
        unsafe { self.alloc.free(self.ptr, self.size) };
    }
}

unsafe extern "C" fn system_alloc(_: *mut c_void, size: usize, align: usize) -> *mut c_void {
    match Layout::from_size_align(size, align) {
        // SAFETY: the layout has a size, as `alloc` needs.
        Ok(layout) if layout.size() > 0 => unsafe { std::alloc::alloc(layout) }.cast(),
        _ => ptr::null_mut(),
    }
}

unsafe extern "C" fn system_free(_: *mut c_void, ptr: *mut c_void, size: usize, align: usize) {
    if ptr.is_null() {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(size, align) {
        // SAFETY: `system_alloc` returned `ptr` for this layout, as its
        // callers promise.
        unsafe { std::alloc::dealloc(ptr.cast(), layout) }
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic".to_owned()
    }
}

/// Runs `f`, catching a panic as its message.
pub(crate) fn catch<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        crate::tests::hook::fire();
        f()
    }))
    .map_err(|p| panic_message(&*p))
}

/// A message for C: `s`, or an empty string where it holds a NUL.
pub(crate) fn text(s: String) -> CString {
    CString::new(s).unwrap_or_default()
}

/// What an entry point runs on: a decoder or an encoder, which keeps what
/// its last call reported.
pub(crate) trait Handle {
    /// Forgets what the last call reported.
    fn forget(&mut self);
    /// Makes the codec inside new, after a panic left it in any state.
    fn reset(&mut self);
    /// Keeps the message of the call's failure.
    fn keep(&mut self, message: CString);
}

/// Runs an entry point on `h`: forgets what the last call reported, and
/// keeps the failure's message, or the panic's, resetting `h` after one. A
/// NULL `h` is `PNJ2K_INVALID_ARGUMENT`, with nowhere to keep a message.
///
/// # Safety
///
/// `h` is NULL or a live decoder or encoder that no other thread is using.
pub(crate) unsafe fn with<H: Handle>(
    h: *mut H,
    f: impl FnOnce(&mut H) -> Result<(), Fail>,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    let Some(h) = (unsafe { h.as_mut() }) else {
        return PNJ2K_INVALID_ARGUMENT;
    };
    h.forget();
    let fail = match catch(|| f(h)) {
        Ok(Ok(())) => return PNJ2K_OK,
        Ok(Err(fail)) => fail,
        Err(message) => {
            h.reset();
            Fail::Panic(message)
        }
    };
    h.forget();
    h.keep(text(fail.message()));
    fail.status()
}

/// Runs an entry point that takes no decoder, and so keeps no message.
pub(crate) fn guard(f: impl FnOnce() -> Result<(), Fail>) -> pnj2k_status {
    match catch(f) {
        Ok(Ok(())) => PNJ2K_OK,
        Ok(Err(e)) => e.status(),
        Err(_) => PNJ2K_INTERNAL,
    }
}

/// A static description of `status`.
pub(crate) fn status_text(status: u32) -> &'static CStr {
    const ALL: [(pnj2k_status, &CStr); 15] = [
        (PNJ2K_OK, c"success"),
        (
            PNJ2K_NOT_JPEG2000,
            c"not a JPEG 2000 codestream or JP2 file",
        ),
        (
            PNJ2K_TRUNCATED,
            c"the data ends before the main header does",
        ),
        (PNJ2K_INVALID_DATA, c"a header holds an invalid value"),
        (PNJ2K_UNSUPPORTED, c"unsupported codestream"),
        (PNJ2K_LIMIT_EXCEEDED, c"the image exceeds the limits"),
        (
            PNJ2K_INVALID_REQUEST,
            c"invalid request for this codestream",
        ),
        (
            PNJ2K_DATA_MISMATCH,
            c"the data is not the data the codestream was parsed from",
        ),
        (
            PNJ2K_STRICT,
            c"strict mode refused a departure from the standard",
        ),
        (PNJ2K_CANCELLED, c"cancelled"),
        (PNJ2K_INVALID_ARGUMENT, c"invalid argument"),
        (PNJ2K_BUFFER_TOO_SMALL, c"the buffer is too small"),
        (PNJ2K_OUT_OF_MEMORY, c"out of memory"),
        (PNJ2K_INTERNAL, c"internal error"),
        (PNJ2K_INVALID_IMAGE, c"not an image to encode"),
    ];
    ALL.iter()
        .find(|(s, _)| *s == status)
        .map_or(c"unknown status", |(_, text)| text)
}
