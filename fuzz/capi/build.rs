//! A dependency's DLL cannot link with `/include:main`, which cargo fuzz
//! hands every link on MSVC, so there the fuzz binary takes it alone and
//! the build runs as `cargo fuzz build --no-include-main-msvc`.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/include:main");
    }
}
