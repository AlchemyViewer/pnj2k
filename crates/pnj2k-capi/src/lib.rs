//! The C API of [pnj2k], the JPEG 2000 codec.
//!
//! C programs include `include/pnj2k.h`, which `cargo xtask header` generates
//! from this crate, and link the static or shared library it builds.
//!
//! [pnj2k]: https://docs.rs/pnj2k

/// The version of the ABI this library implements.
///
/// It increases with every change that would break a program built against
/// an earlier header.
pub const PNJ2K_ABI_VERSION: u32 = 1;

/// Returns the ABI version this library was built with.
///
/// A program compares it with the `PNJ2K_ABI_VERSION` its header defines,
/// and refuses to use a library built for another.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_abi_version() -> u32 {
    PNJ2K_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
