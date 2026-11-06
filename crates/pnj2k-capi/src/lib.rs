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
//! - Functions that can fail return `pnj2k_status`, a `uint32_t`. Decoder
//!   and encoder calls also store a message returned by
//!   `pnj2k_decoder_last_error` or `pnj2k_encoder_last_error`.
//! - Entry points catch panics and return `PNJ2K_INTERNAL`.
//! - Pointers are checked for NULL. Sizes and strides use checked arithmetic
//!   and are checked against the data they describe.

#![allow(non_camel_case_types)]

// The structs' sizes and offsets are fixed for 64-bit targets, which every
// field's place and every `struct_size` the library takes assume.
#[cfg(not(target_pointer_width = "64"))]
compile_error!("the C API's struct layouts are defined for 64-bit targets only");

mod codestream;
mod decoder;
mod encoder;
mod ffi;
mod params;
mod types;

pub use codestream::*;
pub use decoder::*;
pub use encoder::*;
pub use types::*;

#[cfg(test)]
mod tests;

/// The version of the ABI this library implements: every struct's layout,
/// and every function's, constant's and status's meaning.
///
/// It increases with every change that would break a program built against
/// an earlier header. Adding a function, a constant, an enumeration value,
/// a status, or a field in a struct's `reserved` bytes or at its end, which
/// `struct_size` tells apart, does not.
pub const PNJ2K_ABI_VERSION: u32 = 3;

/// Returns the ABI version this library was built with.
///
/// A program compares it with the `PNJ2K_ABI_VERSION` its header defines,
/// and refuses to use a library built for another.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_abi_version() -> u32 {
    PNJ2K_ABI_VERSION
}

const VERSION: &std::ffi::CStr = match std::ffi::CStr::from_bytes_with_nul(
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes(),
) {
    Ok(v) => v,
    Err(_) => panic!("the version holds a NUL"),
};

/// Returns the library's version, `major.minor.patch`, as a static string.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_version() -> *const std::ffi::c_char {
    VERSION.as_ptr()
}
