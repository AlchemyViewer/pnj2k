//! Transcoding Part 1 codestreams to HTJ2K.

use std::cell::RefCell;

use js_sys::{Object, Reflect, Uint8Array};
use pnj2k::transcode::{Layers, TranscodeParams};
use wasm_bindgen::prelude::*;

use crate::codestream::Codestream;
use crate::js::{self, Options};
use crate::types::{TranscodeFileOptions, TranscodeOptions, Transcoded};

/// The keys of `TranscodeOptions`.
const TRANSCODE_KEYS: &[&str] = &["layers", "magnitudeBound"];

/// The transcode parameters `options` asks for.
fn params(options: &Options) -> Result<TranscodeParams, JsValue> {
    let mut params = TranscodeParams::new();
    if let Some(layers) = options.choice("layers", &["one", "kept", "exact"])? {
        params = params.layers(match layers.as_str() {
            "kept" => Layers::Kept,
            "exact" => Layers::Exact,
            _ => Layers::One,
        });
    }
    if let Some(b) = options.integer("magnitudeBound", 8, 74)? {
        params = params.magnitude_bound(Some(b as u8));
    }
    Ok(params)
}

/// The transcoder kept for `params`: made again where they changed, as the
/// transcoder's parameters are its own from when it is made.
fn kept(
    slot: &mut Option<(TranscodeParams, pnj2k::transcode::Transcoder)>,
    params: TranscodeParams,
) -> &mut pnj2k::transcode::Transcoder {
    if slot.as_ref().is_none_or(|(p, _)| *p != params) {
        *slot = Some((params, pnj2k::transcode::Transcoder::new(params)));
    }
    let Some((_, transcoder)) = slot else {
        unreachable!("the slot was filled above")
    };
    transcoder
}

/// Transcodes `data`, which `cs` was parsed from, as `params` asks.
fn run(
    slot: &mut Option<(TranscodeParams, pnj2k::transcode::Transcoder)>,
    params: TranscodeParams,
    cs: &pnj2k::Codestream,
    data: &[u8],
) -> Result<Transcoded, JsValue> {
    let mut out = Vec::new();
    let report = kept(slot, params)
        .transcode_into(cs, data, &mut out)
        .map_err(js::thrown)?;
    let o = Object::new();
    // Setting a property of a new, ordinary object cannot fail.
    let _ = Reflect::set(&o, &"data".into(), &Uint8Array::from(out.as_slice()));
    let _ = Reflect::set(&o, &"report".into(), &js::transcode_report(&report));
    Ok(o.unchecked_into())
}

/// A transcoder from Part 1 codestreams to HTJ2K ones, and from JP2 files
/// to JPH files, which keeps its memory from one transcode to the next.
///
/// A transcode rewrites the coded data without decoding it to pixels, and
/// decodes at full quality to the samples the input decodes to.
#[wasm_bindgen]
#[derive(Debug, Default)]
pub struct Transcoder {
    inner: Option<(TranscodeParams, pnj2k::transcode::Transcoder)>,
}

#[wasm_bindgen]
impl Transcoder {
    /// A transcoder.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Transcoder {
        Self::default()
    }

    /// Transcodes the data `codestream` holds: a whole file, or a prefix,
    /// of which it gives the quality layers the prefix holds whole.
    /// `report.layersHeld` counts them.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` with code `"truncated"` where the codestream is
    /// not `ready`; with code `"invalidRequest"` for a prefix that holds no
    /// layer whole; in strict mode, where the input is damaged; and with
    /// code `"unsupported"` for input HTJ2K cannot hold. A lenient
    /// transcode repairs what a lenient decode works around, and says so
    /// in its report. A `TypeError` or `RangeError` for an option of the
    /// wrong type or out of range.
    pub fn transcode(
        &mut self,
        codestream: &Codestream,
        options: Option<TranscodeOptions>,
    ) -> Result<Transcoded, JsValue> {
        let options = Options::new(
            options.map_or(JsValue::UNDEFINED, Into::into),
            "options",
            TRANSCODE_KEYS,
        )?;
        let params = params(&options)?;
        let (cs, data) = codestream.parsed().map_err(js::thrown)?;
        run(&mut self.inner, params, cs, data)
    }
}

thread_local! {
    /// The transcoder of [`transcode`]'s calls.
    static TRANSCODER: RefCell<Option<(TranscodeParams, pnj2k::transcode::Transcoder)>> =
        const { RefCell::new(None) };
}

/// Transcodes a Part 1 codestream to an HTJ2K one, or a JP2 file to a JPH
/// file, in one call, as `Transcoder.transcode` does.
///
/// # Errors
///
/// As `Transcoder.transcode`, and as the parse fails.
#[wasm_bindgen]
pub fn transcode(
    data: &[u8],
    options: Option<TranscodeFileOptions>,
) -> Result<Transcoded, JsValue> {
    let keys: Vec<&str> = js::PARSE_KEYS
        .iter()
        .chain(TRANSCODE_KEYS)
        .copied()
        .collect();
    let options = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        &keys,
    )?;
    let (mode, limits) = js::parse_options(&options)?;
    let params = params(&options)?;
    let cs = pnj2k::Codestream::parse_with_limits(data, mode, limits).map_err(js::thrown)?;
    TRANSCODER.with_borrow_mut(|slot| run(slot, params, &cs, data))
}
