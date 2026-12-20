//! Probing and decoding.

use std::cell::RefCell;

use pnj2k::DecodeRequest;
use wasm_bindgen::prelude::*;

use crate::codestream::Codestream;
use crate::js::{self, Options};
use crate::types::{
    DecodeFileOptions, DecodeOptions, DecodedImage, DecodedPlanes, Info, ProbeOptions,
};

/// The keys of `DecodeOptions`.
pub(crate) const DECODE_KEYS: &[&str] = &[
    "reduce",
    "layers",
    "region",
    "components",
    "format",
    "flipRows",
    "srgb",
    "upsample",
    "interpolate",
    "fixedPoint",
    "floatPlanes",
];

/// A decode request from `options`' decode options.
pub(crate) fn request(options: &Options) -> Result<DecodeRequest<'static>, JsValue> {
    let mut req = DecodeRequest::new();
    if let Some(n) = options.integer("reduce", 0, 32)? {
        req = req.reduce(n as u8);
    }
    if let Some(n) = options.integer("layers", 0, u64::from(u16::MAX))? {
        req = req.layers(n as u16);
    }
    if let Some(r) = options.object("region", &["x", "y", "width", "height"])? {
        let max = u64::from(u32::MAX);
        req = req.region(
            r.required("x", 0, max)? as u32,
            r.required("y", 0, max)? as u32,
            r.required("width", 0, max)? as u32,
            r.required("height", 0, max)? as u32,
        );
    }
    if let Some(c) = options.object("components", &["first", "count"])? {
        let max = u64::from(u16::MAX);
        let first = c.integer("first", 0, max)?.unwrap_or(0) as u16;
        req = match c.integer("count", 0, max)? {
            Some(count) => req.components(first..first.saturating_add(count as u16)),
            None => req.components(first..),
        };
    }
    if let Some(name) = options.choice("format", js::FORMATS)? {
        req = req.format(js::format(&name));
    }
    if let Some(flip) = options.bool("flipRows")? {
        req = req.flip_rows(flip);
    }
    if let Some(srgb) = options.bool("srgb")? {
        req = req.srgb(srgb);
    }
    if let Some(upsample) = options.bool("upsample")? {
        req = req.upsample(upsample);
    }
    if let Some(interpolate) = options.bool("interpolate")? {
        req = req.interpolate(interpolate);
    }
    if let Some(fixed) = options.bool("fixedPoint")? {
        req = req.fixed_point(fixed);
    }
    if let Some(float) = options.bool("floatPlanes")? {
        req = req.float_planes(float);
    }
    Ok(req)
}

/// A decoder, which keeps memory and tables from one decode for the next.
///
/// Decodes of one file after another, or of a stream's longer prefixes, go
/// faster through one decoder than through a new one each.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Decoder {
    inner: pnj2k::Decoder,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen]
impl Decoder {
    /// A decoder.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Decoder {
        Self {
            inner: pnj2k::Decoder::new(),
        }
    }

    /// Decodes the data `codestream` holds.
    ///
    /// A codestream that holds its main header alone decodes to mid-grey,
    /// and a prefix to what it holds, with a `Truncated` warning.
    ///
    /// # Errors
    ///
    /// Throws a `Pnj2kError` with code `"truncated"` where the codestream is
    /// not `ready`, with code `"invalidRequest"` for `floatPlanes`, which
    /// only `decodePlanes` takes, and as the decode fails; a `TypeError` or
    /// `RangeError` for an option of the wrong type or out of range.
    pub fn decode(
        &mut self,
        codestream: &Codestream,
        options: Option<DecodeOptions>,
    ) -> Result<DecodedImage, JsValue> {
        let options = Options::new(
            options.map_or(JsValue::UNDEFINED, Into::into),
            "options",
            DECODE_KEYS,
        )?;
        let req = request(&options)?;
        let (cs, data) = codestream.parsed().map_err(js::thrown)?;
        let image = self.inner.decode(cs, data, &req).map_err(js::thrown)?;
        Ok(js::image(image))
    }

    /// Decodes the data `codestream` holds into a plane for each component,
    /// at its own size, precision and signedness, without scaling to a
    /// pixel format: integers, or with `options.floatPlanes` unrounded
    /// floating-point samples.
    ///
    /// The options do as they do for `decode`, but for `format`, `flipRows`
    /// and `srgb`, which only pixels have.
    ///
    /// # Errors
    ///
    /// As `decode`, and a `Pnj2kError` with code `"invalidRequest"` for
    /// `format`, `flipRows` or `srgb`.
    #[wasm_bindgen(js_name = decodePlanes)]
    pub fn decode_planes(
        &mut self,
        codestream: &Codestream,
        options: Option<DecodeOptions>,
    ) -> Result<DecodedPlanes, JsValue> {
        let options = Options::new(
            options.map_or(JsValue::UNDEFINED, Into::into),
            "options",
            DECODE_KEYS,
        )?;
        let req = request(&options)?;
        let (cs, data) = codestream.parsed().map_err(js::thrown)?;
        let planes = self
            .inner
            .decode_planes(cs, data, &req)
            .map_err(js::thrown)?;
        Ok(js::planes(planes))
    }
}

thread_local! {
    /// The decoder of [`decode`]'s calls.
    static DECODER: RefCell<pnj2k::Decoder> = RefCell::new(pnj2k::Decoder::new());
}

/// Decodes a JPEG 2000 codestream or JP2 file, or a prefix of one that
/// holds its main header and the start of a tile-part, in one call.
///
/// # Errors
///
/// Throws a `Pnj2kError` where the data is not a JPEG 2000 file, is too
/// short, breaks the limits, or, in strict mode, is damaged or truncated;
/// a `TypeError` or `RangeError` for an option of the wrong type or out of
/// range.
#[wasm_bindgen]
pub fn decode(data: &[u8], options: Option<DecodeFileOptions>) -> Result<DecodedImage, JsValue> {
    let keys: Vec<&str> = js::PARSE_KEYS.iter().chain(DECODE_KEYS).copied().collect();
    let options = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        &keys,
    )?;
    let (mode, limits) = js::parse_options(&options)?;
    let req = request(&options)?;
    let cs = pnj2k::Codestream::parse(data, pnj2k::ParseOptions::new().mode(mode).limits(limits))
        .map_err(js::thrown)?;
    let image = DECODER
        .with_borrow_mut(|d| d.decode(&cs, data, &req))
        .map_err(js::thrown)?;
    Ok(js::image(image))
}

/// Decodes a JPEG 2000 codestream or JP2 file, or a prefix of one, into a
/// plane for each component in one call, as `Decoder.decodePlanes` does.
///
/// # Errors
///
/// As `decode`.
#[wasm_bindgen(js_name = decodePlanes)]
pub fn decode_planes(
    data: &[u8],
    options: Option<DecodeFileOptions>,
) -> Result<DecodedPlanes, JsValue> {
    let keys: Vec<&str> = js::PARSE_KEYS.iter().chain(DECODE_KEYS).copied().collect();
    let options = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        &keys,
    )?;
    let (mode, limits) = js::parse_options(&options)?;
    let req = request(&options)?;
    let cs = pnj2k::Codestream::parse(data, pnj2k::ParseOptions::new().mode(mode).limits(limits))
        .map_err(js::thrown)?;
    let planes = DECODER
        .with_borrow_mut(|d| d.decode_planes(&cs, data, &req))
        .map_err(js::thrown)?;
    Ok(js::planes(planes))
}

/// Reads the main header of a JPEG 2000 codestream or JP2 file, quickly and
/// without parsing the rest.
///
/// Takes `options.limits`; a probe has no strict mode.
///
/// # Errors
///
/// Throws a `Pnj2kError` where the data is not a JPEG 2000 file or ends
/// inside its main header.
#[wasm_bindgen]
pub fn probe(data: &[u8], options: Option<ProbeOptions>) -> Result<Info, JsValue> {
    let options = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        &["limits"],
    )?;
    let info = pnj2k::probe_with_limits(data, js::limits(&options)?).map_err(js::thrown)?;
    Ok(js::info(&info))
}
