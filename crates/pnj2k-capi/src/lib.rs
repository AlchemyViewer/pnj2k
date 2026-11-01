//! The C API of [pnj2k], the JPEG 2000 codec.
//!
//! C programs include `include/pnj2k.h`, which `cargo xtask header` generates
//! from this crate, and link the static or shared library it builds.
//! `docs/c-api.md` in the repository describes how to use it.
//!
//! The names are C's, since the header is generated from them: every
//! function, type and constant starts with `pnj2k_` or `PNJ2K_`.
//!
//! - Every struct the caller fills or reads opens with `struct_size`, which
//!   the caller sets to `sizeof` the struct, so that later fields extend it
//!   without breaking programs built against an earlier header. A struct
//!   has no padding: what would be padding is a `reserved` field, zero.
//! - Every function that can fail returns a `pnj2k_status`, a `uint32_t`;
//!   those that take a decoder or an encoder also keep a message on it,
//!   which `pnj2k_decoder_last_error` and `pnj2k_encoder_last_error`
//!   return.
//! - No panic crosses the boundary: each entry point catches one and
//!   returns `PNJ2K_INTERNAL`.
//! - Every pointer is checked for NULL, and every size and stride against
//!   what it describes, with checked arithmetic.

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
