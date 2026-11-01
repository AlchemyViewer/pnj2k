//! Links OpenJPEG for the `openjpeg` feature, from the installed tree that
//! PNJ2K_OPENJPEG_DIR names: a directory holding `lib/` with `openjp2.lib`
//! or `libopenjp2.a` and `include/openjpeg-2.5`, such as a vcpkg triplet's
//! installed directory; and compiles the shim in `csrc/` that drives its
//! encoder.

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
    let root = PathBuf::from(dir);
    // The shim that drives OpenJPEG's encoder as a viewer's upload does.
    println!("cargo:rerun-if-changed=csrc/opj_encode.c");
    cc::Build::new()
        .file("csrc/opj_encode.c")
        .include(root.join("include").join("openjpeg-2.5"))
        .define("OPJ_STATIC", None)
        // As OpenJPEG is built, so that its heap calls go where OpenJPEG's do.
        .static_crt(true)
        .warnings(true)
        .compile("pnj2k_oracle_opj");
    let lib = root.join("lib");
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=openjp2");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // A library built against the static C runtime asks for LIBCMT,
        // whose functions Rust's dynamic runtime already provides.
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt");
    }
}
