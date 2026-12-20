//! Reading option objects, and turning pnj2k's results and errors into
//! JavaScript values.

use js_sys::{
    Array, BigInt64Array, Float32Array, Float64Array, Int32Array, Object, RangeError, Reflect,
    TypeError, Uint8Array, Uint8ClampedArray, Uint16Array,
};
use pnj2k::decode::{DecodedShape, Image, PixelFormat, Pixels, Planes, Reach, Samples};
#[cfg(feature = "transcode")]
use pnj2k::transcode::{Repairs, TranscodeReport};
use pnj2k::{Comment, Component, Error, Limits, Mode, Progression, Warning};
use wasm_bindgen::{JsCast, JsValue};

use crate::types;

/// The largest integer a JavaScript number holds exactly.
pub(crate) const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// An option object of the caller's: `undefined` and `null` read as one with
/// no options set.
pub(crate) struct Options {
    object: Option<Object>,
    /// The object's name in error messages, such as `options.region`.
    name: String,
}

impl Options {
    /// Reads `value` as the option object `name`, whose keys must be among
    /// `known`.
    pub(crate) fn new(value: JsValue, name: &str, known: &[&str]) -> Result<Self, JsValue> {
        let name = name.to_owned();
        if value.is_undefined() || value.is_null() {
            return Ok(Self { object: None, name });
        }
        if !value.is_object() || value.is_function() || Array::is_array(&value) {
            return Err(type_error(&format!("{name} must be an object")));
        }
        let object: Object = value.unchecked_into();
        for key in Object::keys(&object).iter() {
            let key = key.as_string().unwrap_or_default();
            if !known.contains(&key.as_str()) {
                return Err(type_error(&format!(
                    "{name} has no option {key:?}: it takes {}",
                    known.join(", ")
                )));
            }
        }
        Ok(Self {
            object: Some(object),
            name,
        })
    }

    /// The value at `key`, where it is neither `undefined` nor `null`.
    pub(crate) fn value(&self, key: &str) -> Result<Option<JsValue>, JsValue> {
        let Some(object) = &self.object else {
            return Ok(None);
        };
        let value = Reflect::get(object, &JsValue::from_str(key))?;
        Ok((!value.is_undefined() && !value.is_null()).then_some(value))
    }

    /// `key`'s name in error messages.
    pub(crate) fn name(&self, key: &str) -> String {
        format!("{}.{key}", self.name)
    }

    /// A boolean.
    pub(crate) fn bool(&self, key: &str) -> Result<Option<bool>, JsValue> {
        self.value(key)?
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| type_error(&format!("{} must be a boolean", self.name(key))))
            })
            .transpose()
    }

    /// A number.
    pub(crate) fn number(&self, key: &str) -> Result<Option<f64>, JsValue> {
        self.value(key)?
            .map(|v| {
                v.as_f64()
                    .ok_or_else(|| type_error(&format!("{} must be a number", self.name(key))))
            })
            .transpose()
    }

    /// An integer from `min` to `max`.
    pub(crate) fn integer(&self, key: &str, min: u64, max: u64) -> Result<Option<u64>, JsValue> {
        let Some(n) = self.number(key)? else {
            return Ok(None);
        };
        integer(n, min, max, &self.name(key)).map(Some)
    }

    /// An integer from `min` to `max` that must be given.
    pub(crate) fn required(&self, key: &str, min: u64, max: u64) -> Result<u64, JsValue> {
        self.integer(key, min, max)?
            .ok_or_else(|| type_error(&format!("{} must be given", self.name(key))))
    }

    /// A string.
    pub(crate) fn string(&self, key: &str) -> Result<Option<String>, JsValue> {
        self.value(key)?
            .map(|v| {
                v.as_string()
                    .ok_or_else(|| type_error(&format!("{} must be a string", self.name(key))))
            })
            .transpose()
    }

    /// A string among `allowed`.
    pub(crate) fn choice(&self, key: &str, allowed: &[&str]) -> Result<Option<String>, JsValue> {
        let Some(s) = self.string(key)? else {
            return Ok(None);
        };
        if allowed.contains(&s.as_str()) {
            Ok(Some(s))
        } else {
            Err(range_error(&format!(
                "{} is {s:?}, not one of {}",
                self.name(key),
                allowed.join(", ")
            )))
        }
    }

    /// An array.
    #[cfg(feature = "encode")]
    pub(crate) fn array(&self, key: &str) -> Result<Option<Array>, JsValue> {
        self.value(key)?
            .map(|v| array(&v, &self.name(key)))
            .transpose()
    }

    /// An array of strings, each among `allowed`.
    #[cfg(feature = "encode")]
    pub(crate) fn choices(
        &self,
        key: &str,
        allowed: &[&str],
    ) -> Result<Option<Vec<String>>, JsValue> {
        let Some(array) = self.array(key)? else {
            return Ok(None);
        };
        let name = self.name(key);
        array
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let s = v
                    .as_string()
                    .ok_or_else(|| type_error(&format!("{name}[{i}] must be a string")))?;
                if allowed.contains(&s.as_str()) {
                    Ok(s)
                } else {
                    Err(range_error(&format!(
                        "{name}[{i}] is {s:?}, not one of {}",
                        allowed.join(", ")
                    )))
                }
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// An array of `len` integers from `min` to `max`.
    #[cfg(feature = "encode")]
    pub(crate) fn tuple(
        &self,
        key: &str,
        len: u32,
        min: u64,
        max: u64,
    ) -> Result<Option<Vec<u64>>, JsValue> {
        self.value(key)?
            .map(|v| tuple(&v, len, min, max, &self.name(key)))
            .transpose()
    }

    /// An array of pairs of integers from `min` to `max`.
    #[cfg(feature = "encode")]
    pub(crate) fn pairs(
        &self,
        key: &str,
        min: u64,
        max: u64,
    ) -> Result<Option<Vec<(u64, u64)>>, JsValue> {
        let Some(array) = self.array(key)? else {
            return Ok(None);
        };
        let name = self.name(key);
        array
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let pair = tuple(&v, 2, min, max, &format!("{name}[{i}]"))?;
                Ok((pair[0], pair[1]))
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// A nested option object, whose keys must be among `known`.
    pub(crate) fn object(&self, key: &str, known: &[&str]) -> Result<Option<Options>, JsValue> {
        self.value(key)?
            .map(|v| Options::new(v, &self.name(key), known))
            .transpose()
    }
}

/// `value` as an array.
#[cfg(feature = "encode")]
pub(crate) fn array(value: &JsValue, name: &str) -> Result<Array, JsValue> {
    value
        .dyn_ref::<Array>()
        .cloned()
        .ok_or_else(|| type_error(&format!("{name} must be an array")))
}

/// `value` as an array of `len` integers from `min` to `max`.
#[cfg(feature = "encode")]
pub(crate) fn tuple(
    value: &JsValue,
    len: u32,
    min: u64,
    max: u64,
    name: &str,
) -> Result<Vec<u64>, JsValue> {
    let a = value
        .dyn_ref::<Array>()
        .filter(|a| a.length() == len)
        .ok_or_else(|| type_error(&format!("{name} must be an array of {len} numbers")))?;
    a.iter()
        .enumerate()
        .map(|(i, v)| {
            let n = v
                .as_f64()
                .ok_or_else(|| type_error(&format!("{name}[{i}] must be a number")))?;
            integer(n, min, max, &format!("{name}[{i}]"))
        })
        .collect()
}

/// `n` as a signed integer from `min` to `max`.
#[cfg(feature = "encode")]
pub(crate) fn signed(n: f64, min: i64, max: i64, name: &str) -> Result<i64, JsValue> {
    if n.fract() == 0.0 && n >= min as f64 && n <= max as f64 {
        Ok(n as i64)
    } else {
        Err(range_error(&format!(
            "{name} is {n}, not an integer from {min} to {max}"
        )))
    }
}

/// `n` as an integer from `min` to `max`.
pub(crate) fn integer(n: f64, min: u64, max: u64, name: &str) -> Result<u64, JsValue> {
    if n.fract() == 0.0 && n >= min as f64 && n <= max as f64 {
        Ok(n as u64)
    } else {
        Err(range_error(&format!(
            "{name} is {n}, not an integer from {min} to {max}"
        )))
    }
}

/// A `TypeError`.
pub(crate) fn type_error(message: &str) -> JsValue {
    TypeError::new(message).into()
}

/// A `RangeError`.
pub(crate) fn range_error(message: &str) -> JsValue {
    RangeError::new(message).into()
}

/// The keys of [`ParseOptions`](types::ParseOptions).
pub(crate) const PARSE_KEYS: &[&str] = &["strict", "limits"];

/// A parse's mode and limits from `options`' `strict` and `limits`.
pub(crate) fn parse_options(options: &Options) -> Result<(Mode, Limits), JsValue> {
    let mode = if options.bool("strict")? == Some(true) {
        Mode::Strict
    } else {
        Mode::Lenient
    };
    Ok((mode, limits(options)?))
}

/// The limits `options.limits` sets, the rest at their defaults.
pub(crate) fn limits(options: &Options) -> Result<Limits, JsValue> {
    const KEYS: &[&str] = &[
        "maxWidth",
        "maxHeight",
        "maxArea",
        "maxComponents",
        "maxTiles",
        "maxCodeBlocks",
        "maxDecodedBytes",
        "maxLayoutBytes",
        "maxProgressionVolumes",
    ];
    let mut limits = Limits::default();
    let Some(o) = options.object("limits", KEYS)? else {
        return Ok(limits);
    };
    let u32_max = u64::from(u32::MAX);
    if let Some(n) = o.integer("maxWidth", 0, u32_max)? {
        limits = limits.max_width(n as u32);
    }
    if let Some(n) = o.integer("maxHeight", 0, u32_max)? {
        limits = limits.max_height(n as u32);
    }
    if let Some(n) = o.integer("maxArea", 0, MAX_SAFE_INTEGER)? {
        limits = limits.max_area(n);
    }
    if let Some(n) = o.integer("maxComponents", 0, u64::from(u16::MAX))? {
        limits = limits.max_components(n as u16);
    }
    if let Some(n) = o.integer("maxTiles", 0, u32_max)? {
        limits = limits.max_tiles(n as u32);
    }
    if let Some(n) = o.integer("maxCodeBlocks", 0, MAX_SAFE_INTEGER)? {
        limits = limits.max_code_blocks(n);
    }
    if let Some(n) = o.integer("maxDecodedBytes", 0, MAX_SAFE_INTEGER)? {
        limits = limits.max_decoded_bytes(n);
    }
    if let Some(n) = o.integer("maxLayoutBytes", 0, MAX_SAFE_INTEGER)? {
        limits = limits.max_layout_bytes(n);
    }
    if let Some(n) = o.integer("maxProgressionVolumes", 0, u32_max)? {
        limits = limits.max_progression_volumes(n as u32);
    }
    Ok(limits)
}

/// A pnj2k error as an `Error` named `Pnj2kError`, whose `code` names its
/// kind.
pub(crate) fn error(e: &Error) -> JsValue {
    let err = js_sys::Error::new(&e.to_string());
    err.set_name("Pnj2kError");
    set(&err, "code", error_code(e));
    if let Error::Strict(w) = e {
        set(&err, "warning", warning(w));
    }
    err.into()
}

/// [`error`] for `map_err`.
#[expect(
    clippy::needless_pass_by_value,
    reason = "taken by value, to be passed to `map_err` by name"
)]
pub(crate) fn thrown(e: Error) -> JsValue {
    error(&e)
}

fn error_code(e: &Error) -> &'static str {
    match e {
        Error::NotJpeg2000 => "notJpeg2000",
        Error::Truncated => "truncated",
        Error::Invalid { .. } => "invalid",
        Error::Unsupported(_) => "unsupported",
        Error::LimitExceeded { .. } => "limitExceeded",
        Error::InvalidRequest(_) => "invalidRequest",
        Error::InvalidParameter(_) => "invalidParameter",
        Error::InvalidImage(_) => "invalidImage",
        Error::OutOfMemory => "outOfMemory",
        Error::DataMismatch => "dataMismatch",
        Error::Strict(_) => "strict",
        Error::Cancelled => "cancelled",
        Error::Internal(_) => "internal",
        _ => "other",
    }
}

/// Sets `key` on `object`, an object of the bindings' own making.
fn set(object: &Object, key: &str, value: impl Into<JsValue>) {
    // Setting a property of a new, ordinary object cannot fail: it is
    // neither frozen nor a proxy.
    let _ = Reflect::set(object, &JsValue::from_str(key), &value.into());
}

/// `info` as an `Info` object.
pub(crate) fn info(info: &pnj2k::Info) -> types::Info {
    let o = Object::new();
    set(&o, "width", info.width);
    set(&o, "height", info.height);
    set(&o, "xOffset", info.x_offset);
    set(&o, "yOffset", info.y_offset);
    set(&o, "components", info.components);
    set(&o, "precision", info.precision);
    set(&o, "signed", info.signed);
    set(&o, "subsampled", info.subsampled);
    set(&o, "tileWidth", info.tile_width);
    set(&o, "tileHeight", info.tile_height);
    set(&o, "tiles", info.tiles);
    set(&o, "levels", info.levels);
    set(&o, "layers", info.layers);
    set(&o, "progression", progression_name(info.progression));
    set(&o, "reversible", info.reversible);
    set(&o, "colourTransform", info.colour_transform);
    set(&o, "codeBlockWidth", info.code_block_width);
    set(&o, "codeBlockHeight", info.code_block_height);
    set(&o, "ht", info.code_block_style & 0x40 != 0);
    set(&o, "sop", info.sop);
    set(&o, "eph", info.eph);
    set(&o, "profile", info.profile);
    set(&o, "jp2", info.jp2);
    o.unchecked_into()
}

/// The progression order names, in [`Progression`]'s order.
#[cfg(feature = "encode")]
pub(crate) const PROGRESSIONS: &[&str] = &["LRCP", "RLCP", "RPCL", "PCRL", "CPRL"];

fn progression_name(p: Progression) -> &'static str {
    match p {
        Progression::Lrcp => "LRCP",
        Progression::Rlcp => "RLCP",
        Progression::Rpcl => "RPCL",
        Progression::Pcrl => "PCRL",
        Progression::Cprl => "CPRL",
        _ => "unknown",
    }
}

/// The progression order `name`, one of [`PROGRESSIONS`].
#[cfg(feature = "encode")]
pub(crate) fn progression(name: &str) -> Progression {
    match name {
        "RLCP" => Progression::Rlcp,
        "RPCL" => Progression::Rpcl,
        "PCRL" => Progression::Pcrl,
        "CPRL" => Progression::Cprl,
        _ => Progression::Lrcp,
    }
}

/// The pixel format names, in [`PixelFormat`]'s order.
pub(crate) const FORMATS: &[&str] = &[
    "gray8",
    "grayAlpha8",
    "rgb8",
    "rgba8",
    "gray16",
    "grayAlpha16",
    "rgb16",
    "rgba16",
];

fn format_name(f: PixelFormat) -> &'static str {
    match f {
        PixelFormat::Gray8 => "gray8",
        PixelFormat::GrayAlpha8 => "grayAlpha8",
        PixelFormat::Rgb8 => "rgb8",
        PixelFormat::Rgba8 => "rgba8",
        PixelFormat::Gray16 => "gray16",
        PixelFormat::GrayAlpha16 => "grayAlpha16",
        PixelFormat::Rgb16 => "rgb16",
        PixelFormat::Rgba16 => "rgba16",
        _ => "unknown",
    }
}

/// The pixel format `name`, one of [`FORMATS`].
pub(crate) fn format(name: &str) -> PixelFormat {
    match name {
        "gray8" => PixelFormat::Gray8,
        "grayAlpha8" => PixelFormat::GrayAlpha8,
        "rgb8" => PixelFormat::Rgb8,
        "gray16" => PixelFormat::Gray16,
        "grayAlpha16" => PixelFormat::GrayAlpha16,
        "rgb16" => PixelFormat::Rgb16,
        "rgba16" => PixelFormat::Rgba16,
        _ => PixelFormat::Rgba8,
    }
}

/// `w` as a `Warning` object.
fn warning(w: &Warning) -> Object {
    // A warning's kind is its variant's name, which its debug form begins
    // with.
    let debug = format!("{w:?}");
    let kind = debug
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default();
    let o = Object::new();
    set(&o, "kind", kind);
    set(&o, "message", w.to_string());
    o
}

/// `warnings` as an array of `Warning` objects.
pub(crate) fn warnings(warnings: &[Warning]) -> types::Warnings {
    warnings
        .iter()
        .map(warning)
        .collect::<Array>()
        .unchecked_into()
}

/// `reach` as a `Reach` object.
pub(crate) fn reach(reach: &Reach) -> types::Reach {
    // Part 1 has at most 32 levels; the entries past the last that means
    // anything are left out.
    let layers: Vec<Option<u16>> = (0..=32).map(|r| reach.layers(r)).collect();
    let end = layers
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |i| i + 1);
    let array: Array = layers[..end]
        .iter()
        .map(|l| l.map_or(JsValue::NULL, JsValue::from))
        .collect();
    let o = Object::new();
    set(&o, "complete", reach.is_complete());
    set(&o, "layers", array);
    o.unchecked_into()
}

/// `image` as a `DecodedImage` object, its pixels copied out of the
/// module's memory.
pub(crate) fn image(image: Image) -> types::DecodedImage {
    let o = Object::new();
    let format = image.format();
    set(&o, "width", image.width());
    set(&o, "height", image.height());
    set(&o, "format", format_name(format));
    set(&o, "channels", format.channels() as u32);
    set(&o, "bitDepth", format.bits());
    set(&o, "warnings", warnings(image.warnings()));
    set(&o, "reach", reach(image.reach()));
    let data: JsValue = match image.into_pixels() {
        Pixels::U8(v) => Uint8ClampedArray::from(v.as_slice()).into(),
        Pixels::U16(v) => Uint16Array::from(v.as_slice()).into(),
        _ => JsValue::UNDEFINED,
    };
    set(&o, "data", data);
    o.unchecked_into()
}

/// `shape` as a `DecodedShape` object.
pub(crate) fn shape(shape: &DecodedShape) -> types::DecodedShape {
    let o = Object::new();
    set(&o, "width", shape.width);
    set(&o, "height", shape.height);
    set(&o, "format", format_name(shape.format));
    set(&o, "channels", shape.format.channels() as u32);
    set(&o, "bitDepth", shape.format.bits());
    o.unchecked_into()
}

/// `components` as an array of `Component` objects.
pub(crate) fn components(components: &[Component]) -> types::Components {
    components
        .iter()
        .map(|c| {
            let o = Object::new();
            set(&o, "precision", c.precision);
            set(&o, "signed", c.signed);
            set(&o, "dx", c.dx);
            set(&o, "dy", c.dy);
            o
        })
        .collect::<Array>()
        .unchecked_into()
}

/// `comments` as an array of `Comment` objects.
pub(crate) fn comments(comments: &[Comment]) -> types::Comments {
    comments
        .iter()
        .map(|c| {
            let o = Object::new();
            set(&o, "registration", c.registration);
            set(&o, "data", Uint8Array::from(c.data.as_slice()));
            set(
                &o,
                "text",
                c.text().map_or(JsValue::NULL, |t| JsValue::from_str(&t)),
            );
            o
        })
        .collect::<Array>()
        .unchecked_into()
}

/// `planes` as a `DecodedPlanes` object, its samples copied out of the
/// module's memory.
pub(crate) fn planes(planes: Planes) -> types::DecodedPlanes {
    let o = Object::new();
    set(&o, "warnings", warnings(planes.warnings()));
    set(&o, "reach", reach(planes.reach()));
    let array: Array = planes
        .into_planes()
        .into_iter()
        .map(|plane| {
            let p = Object::new();
            let (x, y) = plane.origin();
            set(&p, "width", plane.width());
            set(&p, "height", plane.height());
            set(&p, "x", x);
            set(&p, "y", y);
            set(&p, "precision", plane.precision());
            set(&p, "signed", plane.signed());
            let data: JsValue = match plane.into_samples() {
                Samples::I32(v) => Int32Array::from(v.as_slice()).into(),
                Samples::I64(v) => BigInt64Array::from(v.as_slice()).into(),
                Samples::F32(v) => Float32Array::from(v.as_slice()).into(),
                Samples::F64(v) => Float64Array::from(v.as_slice()).into(),
                _ => JsValue::UNDEFINED,
            };
            set(&p, "data", data);
            p
        })
        .collect();
    set(&o, "planes", array);
    o.unchecked_into()
}

/// The names of [`Repairs`]' flags, in the order of their bits.
#[cfg(feature = "transcode")]
const REPAIRS: &[(Repairs, &str)] = &[
    (Repairs::HEADERS, "headers"),
    (Repairs::MISSING_TILES, "missingTiles"),
    (Repairs::PACKETS, "packets"),
    (Repairs::CODE_BLOCKS, "codeBlocks"),
    (Repairs::COLOUR_TRANSFORM, "colourTransform"),
    (Repairs::COLOUR_TRANSFORM_DEPTH, "colourTransformDepth"),
    (Repairs::PROGRESSION_SAMPLING, "progressionSampling"),
    (Repairs::PROGRESSION_VOLUMES, "progressionVolumes"),
    (Repairs::BOXES, "boxes"),
    (Repairs::PASSED_THROUGH, "passedThrough"),
    (Repairs::BOXES_LEFT_OUT, "boxesLeftOut"),
    (Repairs::REGION_SHIFT, "regionShift"),
    (Repairs::BACKGROUND_BITS, "backgroundBits"),
];

/// `report` as a `TranscodeReport` object.
#[cfg(feature = "transcode")]
pub(crate) fn transcode_report(report: &TranscodeReport) -> types::TranscodeReport {
    let o = Object::new();
    set(&o, "layersHeld", report.layers_held);
    set(&o, "layers", report.layers);
    set(&o, "codeBlocks", report.code_blocks as f64);
    set(&o, "passesDropped", report.passes_dropped as f64);
    set(&o, "codeBlocksDropping", report.code_blocks_dropping as f64);
    set(&o, "extraHtSets", report.extra_ht_sets as f64);
    set(&o, "codeBlocksInexact", report.code_blocks_inexact as f64);
    set(&o, "magnitudeBound", report.magnitude_bound);
    set(&o, "warnings", warnings(&report.warnings));
    let repairs: Array = REPAIRS
        .iter()
        .filter(|(flag, _)| report.repairs.contains(*flag))
        .map(|(_, name)| JsValue::from_str(name))
        .collect();
    set(&o, "repairs", repairs);
    o.unchecked_into()
}
