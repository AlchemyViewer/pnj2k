//! Links OpenJPEG for the `openjpeg` feature, from the installed tree that
//! PNJ2K_OPENJPEG_DIR names: a directory holding `lib/` with `openjp2.lib`
//! or `libopenjp2.a`, such as a vcpkg triplet's installed directory.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PNJ2K_OPENJPEG_DIR");
    if env::var_os("CARGO_FEATURE_OPENJPEG").is_none() {
        return;
    }
    let Some(dir) = env::var_os("PNJ2K_OPENJPEG_DIR") else {
        panic!(
            "the openjpeg feature links OpenJPEG from PNJ2K_OPENJPEG_DIR, \
             an installed tree with lib/openjp2.lib or lib/libopenjp2.a"
        );
    };
    let lib = PathBuf::from(dir).join("lib");
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=openjp2");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // A library built against the static C runtime asks for LIBCMT,
        // whose functions Rust's dynamic runtime already provides.
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt");
    }
}
