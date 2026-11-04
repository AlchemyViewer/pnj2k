//! Links OpenJPEG for the `openjpeg` feature, from the installed tree that
//! PNJ2K_OPENJPEG_DIR names: a directory holding `lib/` with `openjp2.lib`
//! or `libopenjp2.a` and `include/openjpeg-2.5`, such as a vcpkg triplet's
//! installed directory; and compiles the shim in `csrc/` that drives its
//! encoder. Outside MSVC, a `lib/` with no `libopenjp2.a` is taken to hold
//! the shared library, as some distributions ship it alone, which is
//! linked with `lib/` as its run-time search path.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PNJ2K_OPENJPEG_DIR");
    println!("cargo:rustc-check-cfg=cfg(openjpeg_component_weights)");
    if env::var_os("CARGO_FEATURE_OPENJPEG").is_none() {
        return;
    }
    let Some(dir) = env::var_os("PNJ2K_OPENJPEG_DIR") else {
        panic!(
            "the openjpeg feature links OpenJPEG from PNJ2K_OPENJPEG_DIR, \
             an installed tree with lib/openjp2.lib, lib/libopenjp2.a or \
             a shared lib/libopenjp2"
        );
    };
    let root = PathBuf::from(dir);
    let lib = root.join("lib");
    let include = root.join("include").join("openjpeg-2.5");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let shared = !msvc && !lib.join("libopenjp2.a").exists();
    // The shim that drives OpenJPEG's encoder as a viewer's upload does.
    println!("cargo:rerun-if-changed=csrc/opj_encode.c");
    println!(
        "cargo:rerun-if-changed={}",
        include.join("openjpeg.h").display()
    );
    let mut shim = cc::Build::new();
    shim.include(include)
        // As OpenJPEG is built, so that its heap calls go where OpenJPEG's do.
        .static_crt(true)
        .warnings(true);
    if !shared {
        // Outside Windows this gives OpenJPEG's functions hidden
        // visibility, which a shared library cannot resolve.
        shim.define("OPJ_STATIC", None);
    }
    // The component-weighting function belongs to the viewer's patch,
    // not upstream OpenJPEG. Check its declaration with the target compiler.
    let probe = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .join("component_weights.c");
    fs::write(
        &probe,
        "#include \"openjpeg.h\"\nvoid probe(void) { (void)&opj_set_component_weights; }\n",
    )
    .expect("write OpenJPEG capability probe");
    let component_weights = shim
        .clone()
        .file(probe)
        .cargo_metadata(false)
        .cargo_warnings(false)
        .warnings(false)
        .try_compile_intermediates()
        .is_ok();
    if component_weights {
        shim.define("PNJ2K_OPJ_COMPONENT_WEIGHTS", None);
        println!("cargo:rustc-cfg=openjpeg_component_weights");
    }
    shim.file("csrc/opj_encode.c");
    shim.compile("pnj2k_oracle_opj");
    println!("cargo:rustc-link-search=native={}", lib.display());
    if shared {
        println!("cargo:rustc-link-lib=dylib=openjp2");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    } else {
        println!("cargo:rustc-link-lib=static=openjp2");
    }
    if msvc {
        // A library built against the static C runtime asks for LIBCMT,
        // whose functions Rust's dynamic runtime already provides.
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt");
    }
}
