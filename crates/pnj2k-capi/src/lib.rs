//! C API for the [pnj2k] JPEG 2000 codec.
//!
//! Include `include/pnj2k.h` and link the static or shared library built by
//! this crate. `cargo xtask header` generates the header from these types
//! and functions. See `docs/c-api.md` for usage.
//!
//! Names use the C prefixes `pnj2k_` and `PNJ2K_`.
//!
//! - Caller-visible structs start with `struct_size`. Set it to `sizeof`
//!   the struct so later fields can be added without breaking older callers.
//!   Structs use zeroed `reserved` fields wherever padding would occur.
//! - Functions that can fail return `pnj2k_status`, a `uint32_t`. Decoder,
//!   encoder and transcoder calls also store a message returned by
//!   `pnj2k_decoder_last_error`, `pnj2k_encoder_last_error` or
//!   `pnj2k_transcoder_last_error`.
//! - Entry points catch panics and return `PNJ2K_INTERNAL`.
//! - Pointers are checked for NULL. Sizes and strides use checked arithmetic
//!   and are checked against the data they describe.

#![expect(
    non_camel_case_types,
    reason = "the types carry the names the C header gives them"
)]

// The structs' sizes and offsets are fixed for 64-bit targets, which every
// field's place and every `struct_size` the library takes assume.
#[cfg(not(target_pointer_width = "64"))]
compile_error!("the C API's struct layouts are defined for 64-bit targets only");

// The codec refuses big-endian targets, its kernels reading vectors in a
// little-endian target's byte order; said here too so that the C API's
// build names the reason rather than only failing in a dependency.
#[cfg(target_endian = "big")]
compile_error!("the C API, like the codec, builds for little-endian targets only");

// The memory the library keeps for itself: a decoder's and an encoder's
// buffers, parsed codestreams, messages. What it hands to the caller comes
// from the caller's `pnj2k_allocator` whatever this is.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod codestream;
mod decoder;
mod encoder;
mod ffi;
mod params;
mod pool;
mod stream;
mod transcoder;
mod types;

// The crate's root is the C header's one namespace. Every public item of
// these modules is a function or a type the header declares, and
// `cargo xtask header --check` holds the two together, so the modules are
// re-exported whole rather than by a list that would repeat the header.
#[doc(inline)]
pub use codestream::*;
#[doc(inline)]
pub use decoder::*;
#[doc(inline)]
pub use encoder::*;
#[doc(inline)]
pub use pool::*;
#[doc(inline)]
pub use stream::*;
#[doc(inline)]
pub use transcoder::*;
#[doc(inline)]
pub use types::*;

#[cfg(test)]
mod tests;

// What the header's thread rules rest on, checked in every build since the
// handles cross the boundary as raw pointers, which the compiler checks
// nothing of: decoders, encoders, transcoders, planes and tokens move
// between threads, with the warnings and reach a decoder keeps, and
// codestreams, streams, planes and pools are shared.
const _: () = {
    const fn send<T: Send>() {}
    const fn sync<T: Sync>() {}
    send::<pnj2k::Decoder>();
    send::<pnj2k::Encoder>();
    send::<pnj2k::transcode::Transcoder>();
    send::<pnj2k::Warning>();
    send::<pnj2k::decode::Reach>();
    send::<pnj2k::decode::Plane>();
    sync::<pnj2k::decode::Plane>();
    send::<pnj2k::Codestream>();
    sync::<pnj2k::Codestream>();
    send::<pnj2k::Stream>();
    sync::<pnj2k::Stream>();
    send::<pnj2k_cancel>();
    sync::<pnj2k_cancel>();
    send::<pnj2k_pool>();
    sync::<pnj2k_pool>();
};

/// The version of the ABI this library implements.
///
/// The ABI is every struct's layout, and every function's, constant's and
/// status's meaning.
///
/// It increases with every change that would break a program built against
/// an earlier header. Adding a function, a constant, an enumeration value,
/// a status, or a field in a struct's `reserved` bytes or at its end, which
/// `struct_size` tells apart, does not.
pub const PNJ2K_ABI_VERSION: u32 = 7;

/// Returns the ABI version this library was built with.
///
/// A program compares it with the `PNJ2K_ABI_VERSION` its header defines,
/// and refuses to use a library built for another.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_abi_version() -> u32 {
    PNJ2K_ABI_VERSION
}

/// `text`, which ends in its one NUL, as a C string.
const fn c_string(text: &'static str) -> &'static std::ffi::CStr {
    match std::ffi::CStr::from_bytes_with_nul(text.as_bytes()) {
        Ok(s) => s,
        Err(_) => panic!("the version holds a NUL"),
    }
}

const VERSION: &std::ffi::CStr = c_string(concat!(env!("CARGO_PKG_VERSION"), "\0"));

/// The library's name before its version.
const VERSION_STRING: &std::ffi::CStr =
    c_string(concat!("ParanoidJ2K ", env!("CARGO_PKG_VERSION"), "\0"));

/// Returns the library's version, `major.minor.patch`, as a static string.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_version() -> *const std::ffi::c_char {
    VERSION.as_ptr()
}

/// Returns the library's name and version, `ParanoidJ2K major.minor.patch`,
/// as a static string: for a program's log or about box.
///
/// The version is the one `pnj2k_version` returns.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_version_string() -> *const std::ffi::c_char {
    VERSION_STRING.as_ptr()
}
