//! JavaScript bindings of the pnj2k JPEG 2000 codec, built for WebAssembly
//! with wasm-bindgen.
//!
//! `cargo xtask wasm` builds them into an npm package; the README says how
//! to use it. The crate is not for Rust programs, which use `pnj2k` itself.
//!
//! The `encode` and `transcode` features, both on by default, bind the
//! encoder and the transcoder. Without them the module decodes alone, and
//! the linker leaves the rest of pnj2k out: the package's decode-only
//! module is built so.

mod codestream;
mod decode;
#[cfg(feature = "encode")]
mod encode;
mod js;
#[cfg(feature = "transcode")]
mod transcode;
mod types;

use wasm_bindgen::prelude::*;

pub use codestream::Codestream;
pub use decode::{Decoder, decode, decode_planes, probe};
#[cfg(feature = "encode")]
pub use encode::{Encoder, encode, encode_components, resize};
#[cfg(feature = "transcode")]
pub use transcode::{Transcoder, transcode};
pub use types::{
    Comments, Components, DecodeFileOptions, DecodeOptions, DecodedImage, DecodedPlanes,
    DecodedShape, Info, Numbers, Pairs, ParseOptions, ProbeOptions, Reach, Warnings,
};
#[cfg(feature = "encode")]
pub use types::{ComponentImage, EncodeOptions, Pixels, Pixels8, ResizeOptions};
#[cfg(feature = "transcode")]
pub use types::{TranscodeFileOptions, TranscodeOptions, TranscodeReport, Transcoded};

/// The version of pnj2k this module was built from.
#[wasm_bindgen]
#[must_use]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// Sends a panic's message to the console before the module traps, where
/// it would otherwise be lost: a call that panics throws a
/// `WebAssembly.RuntimeError` alone. A module that has trapped may hold
/// broken state, and is best loaded again.
#[wasm_bindgen(start, skip_typescript)]
fn start() {
    std::panic::set_hook(Box::new(|info| console_error(&format!("pnj2k: {info}"))));
}
