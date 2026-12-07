//! Encoding.

use js_sys::{Array, Uint8Array, Uint8ClampedArray, Uint16Array};
use pnj2k::encode::{BlockStyle, Content, Layer};
use pnj2k::jp2::Jp2;
use pnj2k::{EncodeParams, Encoder, ImageRef};
use wasm_bindgen::prelude::*;

use crate::js::{self, MAX_SAFE_INTEGER, Options};
use crate::types::{EncodeOptions, Pixels};

/// The keys of `EncodeOptions`.
const ENCODE_KEYS: &[&str] = &[
    "preset",
    "lossless",
    "ht",
    "levels",
    "codeBlocks",
    "progression",
    "rate",
    "layers",
    "content",
    "jp2",
    "flipRows",
    "dropOpaqueAlpha",
    "fillTransparent",
    "packetLengths",
    "comment",
    "precision",
];

/// An image's samples, copied into the module.
enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
}

impl Samples {
    fn read(pixels: &JsValue) -> Result<Self, JsValue> {
        if let Some(a) = pixels.dyn_ref::<Uint8Array>() {
            Ok(Self::U8(a.to_vec()))
        } else if let Some(a) = pixels.dyn_ref::<Uint8ClampedArray>() {
            Ok(Self::U8(a.to_vec()))
        } else if let Some(a) = pixels.dyn_ref::<Uint16Array>() {
            Ok(Self::U16(a.to_vec()))
        } else {
            Err(js::type_error(
                "pixels must be a Uint8Array, a Uint8ClampedArray or a Uint16Array",
            ))
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::U8(v) => v.len(),
            Self::U16(v) => v.len(),
        }
    }
}

/// The quality layer `value` names.
fn layer(value: JsValue, name: &str) -> Result<Layer, JsValue> {
    if value.as_string().as_deref() == Some("all") {
        return Ok(Layer::All);
    }
    let o = Options::new(value, name, &["bytes", "slope", "psnr"])?;
    let layers = [
        o.integer("bytes", 0, MAX_SAFE_INTEGER)?.map(Layer::Bytes),
        o.number("slope")?.map(Layer::Slope),
        o.number("psnr")?.map(Layer::Psnr),
    ];
    let mut set = layers.into_iter().flatten();
    match (set.next(), set.next()) {
        (Some(layer), None) => Ok(layer),
        _ => Err(js::type_error(&format!(
            "{name} must be \"all\" or an object of one of bytes, slope and psnr"
        ))),
    }
}

/// The encode parameters `options` asks for.
fn params(o: &Options) -> Result<EncodeParams, JsValue> {
    let base = match o.choice("preset", &["default", "secondLife"])?.as_deref() {
        Some("secondLife") => EncodeParams::second_life(),
        _ => EncodeParams::new(),
    };
    let mut b = base.into_builder();
    if let Some(lossless) = o.bool("lossless")? {
        b = b.reversible(lossless);
    }
    if let Some(ht) = o.bool("ht")? {
        b = b.block_style(if ht { BlockStyle::HT } else { BlockStyle::NONE });
    }
    if let Some(levels) = o.integer("levels", 0, 32)? {
        b = b.levels(levels as u8);
    }
    if let Some(value) = o.value("codeBlocks")? {
        let name = o.name("codeBlocks");
        let size = value
            .dyn_ref::<Array>()
            .filter(|a| a.length() == 2)
            .ok_or_else(|| js::type_error(&format!("{name} must be [width, height]")))?;
        let side = |i: u32| -> Result<u32, JsValue> {
            let n = size
                .get(i)
                .as_f64()
                .ok_or_else(|| js::type_error(&format!("{name}[{i}] must be a number")))?;
            Ok(js::integer(n, 4, 1024, &format!("{name}[{i}]"))? as u32)
        };
        b = b.code_blocks(side(0)?, side(1)?);
    }
    if let Some(name) = o.choice("progression", js::PROGRESSIONS)? {
        b = b.progression(js::progression(&name));
    }
    if let Some(rate) = o.number("rate")? {
        b = b.rate(rate);
    }
    if let Some(value) = o.value("layers")? {
        let name = o.name("layers");
        let array = value
            .dyn_ref::<Array>()
            .ok_or_else(|| js::type_error(&format!("{name} must be an array")))?;
        let layers = array
            .iter()
            .enumerate()
            .map(|(i, v)| layer(v, &format!("{name}[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        b = b.layers(&layers);
    }
    if let Some(content) = o.choice("content", &["colour", "data", "normal"])? {
        b = b.content(match content.as_str() {
            "data" => Content::Data,
            "normal" => Content::Normal,
            _ => Content::Colour,
        });
    }
    if o.bool("jp2")? == Some(true) {
        b = b.jp2(Jp2::new());
    }
    if let Some(flip) = o.bool("flipRows")? {
        b = b.flip_rows(flip);
    }
    if let Some(drop) = o.bool("dropOpaqueAlpha")? {
        b = b.drop_opaque_alpha(drop);
    }
    if let Some(fill) = o.bool("fillTransparent")? {
        b = b.fill_transparent(fill);
    }
    if let Some(plt) = o.bool("packetLengths")? {
        b = b.packet_lengths(plt);
    }
    if let Some(text) = o.string("comment")? {
        b = b.comment(&text);
    }
    b.build().map_err(js::thrown)
}

/// Encodes an image of interleaved samples, row after row with no padding,
/// into a JPEG 2000 codestream, or a JP2 file with `options.jp2`.
///
/// The channels are the samples' length over `width × height`, 1 to 16 of
/// them; a `Uint16Array`'s samples are of `options.precision` bits.
///
/// # Errors
///
/// Throws a `Pnj2kError` with code `"invalidParameter"` for parameters no
/// image can be encoded with, or that this one cannot; a `TypeError` or
/// `RangeError` for pixels or an option of the wrong type or out of
/// range.
#[wasm_bindgen]
pub fn encode(
    pixels: &Pixels,
    width: u32,
    height: u32,
    options: Option<EncodeOptions>,
) -> Result<Vec<u8>, JsValue> {
    let o = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        ENCODE_KEYS,
    )?;
    let samples = Samples::read(pixels)?;
    let area = width as usize * height as usize;
    let channels = samples.len().checked_div(area).unwrap_or(0);
    if !(1..=16).contains(&channels) || channels * area != samples.len() {
        return Err(js::range_error(&format!(
            "pixels holds {} samples, which is not {width} × {height} pixels of 1 to 16 channels",
            samples.len()
        )));
    }
    let precision = o.integer("precision", 1, 16)?;
    let mut encoder = Encoder::new(params(&o)?);
    let stride = channels * width as usize;
    let encoded = match &samples {
        Samples::U8(v) => {
            if precision.is_some() {
                return Err(js::type_error(
                    "options.precision is for a Uint16Array's samples",
                ));
            }
            encoder.encode(&ImageRef::new(v, width, height, stride, channels as u8))
        }
        Samples::U16(v) => {
            let mut image =
                pnj2k::encode::ImageRef16::new(v, width, height, stride, channels as u8);
            if let Some(bits) = precision {
                image = image.precision(bits as u8);
            }
            encoder.encode16(&image)
        }
    };
    encoded.map_err(js::thrown)
}
