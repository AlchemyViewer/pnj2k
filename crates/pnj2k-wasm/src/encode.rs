//! Encoding and resizing.

use std::cell::RefCell;

use js_sys::{Array, BigInt64Array, Int32Array, Uint8Array, Uint8ClampedArray, Uint16Array};
use pnj2k::encode::{
    BlockStyle, ComponentParams, ComponentSamples, Content, HtSets, ImageRef16, Layer, Markers,
    PlanarImage, PlaneRef, Profile, ProgressionChange, Quantisation, QuantisationStyle, Roi,
    TileAllocation, TileParts, Tiles, Weighting,
};
use pnj2k::jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2, Palette, Resolution};
use pnj2k::{EncodeParams, ImageRef};
use wasm_bindgen::prelude::*;

use crate::js::{self, MAX_SAFE_INTEGER, Options};
use crate::types::{ComponentImage, EncodeOptions, Pixels, Pixels8, ResizeOptions};

/// The keys of `EncodeOptions`.
const ENCODE_KEYS: &[&str] = &[
    "preset",
    "lossless",
    "ht",
    "blockStyle",
    "htSets",
    "levels",
    "codeBlocks",
    "precincts",
    "quantisation",
    "progression",
    "progressionChanges",
    "rate",
    "layers",
    "tiles",
    "tileParts",
    "tileAllocation",
    "colourTransform",
    "componentParams",
    "markers",
    "packetLengths",
    "profile",
    "roi",
    "content",
    "weighting",
    "weightingStrength",
    "alphaWeight",
    "qualityCap",
    "resize",
    "flipRows",
    "dropOpaqueAlpha",
    "fillTransparent",
    "comments",
    "registration",
    "jp2",
    "precision",
];

/// The code-block style flags, by bit.
const BLOCK_STYLES: &[&str] = &[
    "bypass",
    "reset",
    "terminateAll",
    "verticallyCausal",
    "predictable",
    "segmentation",
    "ht",
];

/// The optional markers, by bit.
const MARKERS: &[&str] = &["sop", "eph", "tlm", "plt", "plm", "ppm", "ppt"];

/// Samples copied into the module.
enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
}

impl Samples {
    /// Reads `value`'s samples: 8 or 16-bit ones, and with `wide` 32 and
    /// 64-bit ones too.
    fn read(value: &JsValue, name: &str, wide: bool) -> Result<Self, JsValue> {
        if let Some(a) = value.dyn_ref::<Uint8Array>() {
            Ok(Self::U8(a.to_vec()))
        } else if let Some(a) = value.dyn_ref::<Uint8ClampedArray>() {
            Ok(Self::U8(a.to_vec()))
        } else if let Some(a) = value.dyn_ref::<Uint16Array>() {
            Ok(Self::U16(a.to_vec()))
        } else if let Some(a) = value.dyn_ref::<Int32Array>().filter(|_| wide) {
            Ok(Self::I32(a.to_vec()))
        } else if let Some(a) = value.dyn_ref::<BigInt64Array>().filter(|_| wide) {
            Ok(Self::I64(a.to_vec()))
        } else if wide {
            Err(js::type_error(&format!(
                "{name} must be a Uint8Array, Uint8ClampedArray, Uint16Array, Int32Array \
                 or BigInt64Array"
            )))
        } else {
            Err(js::type_error(&format!(
                "{name} must be a Uint8Array, a Uint8ClampedArray or a Uint16Array"
            )))
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::U8(v) => v.len(),
            Self::U16(v) => v.len(),
            Self::I32(v) => v.len(),
            Self::I64(v) => v.len(),
        }
    }

    fn component(&self) -> ComponentSamples<'_> {
        match self {
            Self::U8(v) => ComponentSamples::U8(v),
            Self::U16(v) => ComponentSamples::U16(v),
            Self::I32(v) => ComponentSamples::I32(v),
            Self::I64(v) => ComponentSamples::I64(v),
        }
    }
}

/// The channels of `len` interleaved samples over `width × height` pixels,
/// 1 to 16 of them.
fn channels(len: usize, width: u32, height: u32) -> Result<usize, JsValue> {
    let wrong = || {
        js::range_error(&format!(
            "pixels holds {len} samples, which is not {width} × {height} pixels of 1 to 16 channels"
        ))
    };
    // Each product can pass a 32-bit usize, as wasm32's is.
    let area = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(wrong)?;
    let channels = len.checked_div(area).unwrap_or(0);
    if (1..=16).contains(&channels) && channels.checked_mul(area) == Some(len) {
        Ok(channels)
    } else {
        Err(wrong())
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

/// The bits of the flags `names` names, of `flags`, which lists each by its
/// bit.
fn bits(names: &[String], flags: &[&str]) -> u8 {
    names
        .iter()
        .filter_map(|n| flags.iter().position(|f| f == n))
        .fold(0, |bits, i| bits | 1 << i)
}

/// `bits` with those of `flag` set or cleared, as `on` says.
fn with(bits: u8, flag: u8, on: bool) -> u8 {
    if on { bits | flag } else { bits & !flag }
}

/// The code-block style `o.blockStyle` and `o.ht` give, where either is
/// set.
fn block_style(o: &Options) -> Result<Option<BlockStyle>, JsValue> {
    let names = o.choices("blockStyle", BLOCK_STYLES)?;
    let mut bits = names.map(|names| bits(&names, BLOCK_STYLES));
    if let Some(ht) = o.bool("ht")? {
        bits = Some(with(bits.unwrap_or(0), BlockStyle::HT.bits(), ht));
    }
    bits.map(|bits| {
        BlockStyle::from_bits(bits).ok_or_else(|| {
            js::range_error(&format!(
                "{} is not a code-block style",
                o.name("blockStyle")
            ))
        })
    })
    .transpose()
}

/// Precinct exponents from `o.precincts`.
fn precincts(o: &Options) -> Result<Option<Vec<(u8, u8)>>, JsValue> {
    Ok(o.pairs("precincts", 0, 15)?
        .map(|pairs| pairs.iter().map(|&(x, y)| (x as u8, y as u8)).collect()))
}

/// The quantisation `o.quantisation` sets.
fn quantisation(o: &Options) -> Result<Option<Quantisation>, JsValue> {
    let Some(q) = o.object("quantisation", &["style", "step", "guardBits"])? else {
        return Ok(None);
    };
    let mut quantisation = Quantisation::new();
    if let Some(style) = q.choice("style", &["expounded", "derived"])? {
        quantisation = quantisation.style(if style == "derived" {
            QuantisationStyle::Derived
        } else {
            QuantisationStyle::Expounded
        });
    }
    if let Some(step) = q.number("step")? {
        quantisation = quantisation.step(step);
    }
    if let Some(bits) = q.integer("guardBits", 0, 7)? {
        quantisation = quantisation.guard_bits(bits as u8);
    }
    Ok(Some(quantisation))
}

/// The component parameters `value` gives, and their component.
fn component_params(value: JsValue, name: &str) -> Result<(u16, ComponentParams), JsValue> {
    const KEYS: &[&str] = &[
        "component",
        "levels",
        "lossless",
        "codeBlocks",
        "blockStyle",
        "ht",
        "precincts",
        "quantisation",
    ];
    let o = Options::new(value, name, KEYS)?;
    let component = o.required("component", 0, u64::from(u16::MAX))? as u16;
    let mut params = ComponentParams::new();
    if let Some(levels) = o.integer("levels", 0, 32)? {
        params = params.levels(levels as u8);
    }
    if let Some(lossless) = o.bool("lossless")? {
        params = params.reversible(lossless);
    }
    if let Some(size) = o.tuple("codeBlocks", 2, 4, 1024)? {
        params = params.code_blocks(size[0] as u32, size[1] as u32);
    }
    if let Some(style) = block_style(&o)? {
        params = params.block_style(style);
    }
    if let Some(precincts) = precincts(&o)? {
        params = params.precincts(&precincts);
    }
    if let Some(quantisation) = quantisation(&o)? {
        params = params.quantisation(quantisation);
    }
    Ok((component, params))
}

/// The progression change `value` gives.
fn progression_change(value: JsValue, name: &str) -> Result<ProgressionChange, JsValue> {
    let o = Options::new(
        value,
        name,
        &["progression", "resolutions", "components", "layerEnd"],
    )?;
    let progression = o
        .choice("progression", js::PROGRESSIONS)?
        .ok_or_else(|| js::type_error(&format!("{} must be given", o.name("progression"))))?;
    let resolutions = o
        .tuple("resolutions", 2, 0, 33)?
        .ok_or_else(|| js::type_error(&format!("{} must be given", o.name("resolutions"))))?;
    let components = o
        .tuple("components", 2, 0, u64::from(u16::MAX))?
        .ok_or_else(|| js::type_error(&format!("{} must be given", o.name("components"))))?;
    let layer_end = o.required("layerEnd", 0, u64::from(u16::MAX))?;
    Ok(ProgressionChange::new(
        js::progression(&progression),
        resolutions[0] as u8..resolutions[1] as u8,
        components[0] as u16..components[1] as u16,
        layer_end as u16,
    ))
}

/// The region of interest `o.roi` gives.
fn roi(o: &Options) -> Result<Option<Roi>, JsValue> {
    let Some(r) = o.object("roi", &["rects", "mask", "components"])? else {
        return Ok(None);
    };
    let mut roi = Roi::new();
    if let Some(rects) = r.array("rects")? {
        let max = u64::from(u32::MAX);
        for (i, rect) in rects.iter().enumerate() {
            let name = format!("{}[{i}]", r.name("rects"));
            let rect = Options::new(rect, &name, &["x", "y", "width", "height"])?;
            roi = roi.rect(
                rect.required("x", 0, max)? as u32,
                rect.required("y", 0, max)? as u32,
                rect.required("width", 0, max)? as u32,
                rect.required("height", 0, max)? as u32,
            );
        }
    }
    if let Some(mask) = r.object("mask", &["width", "height", "inside"])? {
        let max = u64::from(u32::MAX);
        let width = mask.required("width", 0, max)? as u32;
        let height = mask.required("height", 0, max)? as u32;
        let inside = mask
            .value("inside")?
            .ok_or_else(|| js::type_error(&format!("{} must be given", mask.name("inside"))))?;
        let inside: Vec<bool> = if let Some(a) = inside.dyn_ref::<Uint8Array>() {
            a.to_vec().into_iter().map(|v| v != 0).collect()
        } else if let Some(a) = inside.dyn_ref::<Array>() {
            let name = mask.name("inside");
            a.iter()
                .enumerate()
                .map(|(i, v)| {
                    v.as_bool()
                        .ok_or_else(|| js::type_error(&format!("{name}[{i}] must be a boolean")))
                })
                .collect::<Result<_, _>>()?
        } else {
            return Err(js::type_error(&format!(
                "{} must be a Uint8Array or an array",
                mask.name("inside")
            )));
        };
        roi = roi.mask(width, height, inside);
    }
    if let Some(components) = r.array("components")? {
        let name = r.name("components");
        let components = components
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let n = v
                    .as_f64()
                    .ok_or_else(|| js::type_error(&format!("{name}[{i}] must be a number")))?;
                Ok(js::integer(n, 0, u64::from(u16::MAX), &format!("{name}[{i}]"))? as u16)
            })
            .collect::<Result<Vec<_>, JsValue>>()?;
        roi = roi.components(&components);
    }
    Ok(Some(roi))
}

/// A resolution of `value`: `{ vertical, horizontal }`, each `[numerator,
/// denominator, exponent]`.
fn resolution(value: JsValue, name: &str) -> Result<Resolution, JsValue> {
    let o = Options::new(value, name, &["vertical", "horizontal"])?;
    let axis = |key: &str| -> Result<(u16, u16, i8), JsValue> {
        let name = o.name(key);
        let value = o
            .value(key)?
            .ok_or_else(|| js::type_error(&format!("{name} must be given")))?;
        let a = value
            .dyn_ref::<Array>()
            .filter(|a| a.length() == 3)
            .ok_or_else(|| {
                js::type_error(&format!(
                    "{name} must be [numerator, denominator, exponent]"
                ))
            })?;
        let number = |i: u32| {
            a.get(i)
                .as_f64()
                .ok_or_else(|| js::type_error(&format!("{name}[{i}] must be a number")))
        };
        let max = u64::from(u16::MAX);
        Ok((
            js::integer(number(0)?, 0, max, &format!("{name}[0]"))? as u16,
            js::integer(number(1)?, 0, max, &format!("{name}[1]"))? as u16,
            js::signed(number(2)?, -128, 127, &format!("{name}[2]"))? as i8,
        ))
    };
    Ok(Resolution::new(axis("vertical")?, axis("horizontal")?))
}

/// The JP2 header `o.jp2` asks for, where it asks for a JP2 file.
fn jp2(o: &Options) -> Result<Option<Jp2>, JsValue> {
    const KEYS: &[&str] = &[
        "colour",
        "colourspaceUnknown",
        "palette",
        "mapping",
        "channels",
        "captureResolution",
        "displayResolution",
    ];
    let Some(value) = o.value("jp2")? else {
        return Ok(None);
    };
    if let Some(write) = value.as_bool() {
        return Ok(write.then(Jp2::new));
    }
    let j = Options::new(value, &o.name("jp2"), KEYS)?;
    let mut jp2 = Jp2::new();
    if let Some(colour) = j.value("colour")? {
        if let Some(icc) = colour.dyn_ref::<Uint8Array>() {
            jp2 = jp2.colour(Colour::Icc(icc.to_vec()));
        } else if let Some(n) = colour.as_f64() {
            let n = js::integer(n, 0, u64::from(u32::MAX), &j.name("colour"))?;
            jp2 = jp2.colour(Colour::Enumerated(n as u32));
        } else {
            return Err(js::type_error(&format!(
                "{} must be an enumerated colour space's number or an ICC profile's bytes",
                j.name("colour")
            )));
        }
    }
    if let Some(unknown) = j.bool("colourspaceUnknown")? {
        jp2 = jp2.colourspace_unknown(unknown);
    }
    let mapping = j
        .array("mapping")?
        .map(|a| {
            let name = j.name("mapping");
            a.iter()
                .enumerate()
                .map(|(i, v)| {
                    let m =
                        Options::new(v, &format!("{name}[{i}]"), &["component", "paletteColumn"])?;
                    let component = m.required("component", 0, u64::from(u16::MAX))? as u16;
                    Ok(match m.integer("paletteColumn", 0, 255)? {
                        Some(column) => ComponentMapping::palette(component, column as u8),
                        None => ComponentMapping::direct(component),
                    })
                })
                .collect::<Result<Vec<_>, JsValue>>()
        })
        .transpose()?;
    match (j.object("palette", &["columns", "values"])?, mapping) {
        (Some(p), Some(mapping)) => {
            let columns = p
                .array("columns")?
                .ok_or_else(|| js::type_error(&format!("{} must be given", p.name("columns"))))?;
            let name = p.name("columns");
            let columns = columns
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let c = Options::new(v, &format!("{name}[{i}]"), &["bits", "signed"])?;
                    let bits = c.required("bits", 1, 38)? as u8;
                    Ok((bits, c.bool("signed")?.unwrap_or(false)))
                })
                .collect::<Result<Vec<_>, JsValue>>()?;
            let values = p
                .array("values")?
                .ok_or_else(|| js::type_error(&format!("{} must be given", p.name("values"))))?;
            let name = p.name("values");
            let max = MAX_SAFE_INTEGER as i64;
            let values = values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let n = v
                        .as_f64()
                        .ok_or_else(|| js::type_error(&format!("{name}[{i}] must be a number")))?;
                    js::signed(n, -max, max, &format!("{name}[{i}]"))
                })
                .collect::<Result<Vec<_>, JsValue>>()?;
            jp2 = jp2.palette(Palette::new(&columns, values), &mapping);
        }
        (None, None) => {}
        _ => {
            return Err(js::type_error(&format!(
                "{} and {} go together",
                j.name("palette"),
                j.name("mapping")
            )));
        }
    }
    if let Some(channels) = j.array("channels")? {
        let name = j.name("channels");
        let channels = channels
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let c = Options::new(
                    v,
                    &format!("{name}[{i}]"),
                    &["channel", "kind", "association"],
                )?;
                let max = u64::from(u16::MAX);
                Ok(ChannelDefinition::new(
                    c.required("channel", 0, max)? as u16,
                    c.required("kind", 0, max)? as u16,
                    c.required("association", 0, max)? as u16,
                ))
            })
            .collect::<Result<Vec<_>, JsValue>>()?;
        jp2 = jp2.channels(&channels);
    }
    if let Some(r) = j.value("captureResolution")? {
        jp2 = jp2.capture_resolution(resolution(r, &j.name("captureResolution"))?);
    }
    if let Some(r) = j.value("displayResolution")? {
        jp2 = jp2.display_resolution(resolution(r, &j.name("displayResolution"))?);
    }
    Ok(Some(jp2))
}

/// The encode parameters `o` asks for.
fn params(o: &Options) -> Result<EncodeParams, JsValue> {
    let base = match o.choice("preset", &["default", "secondLife"])?.as_deref() {
        Some("secondLife") => EncodeParams::second_life(),
        _ => EncodeParams::new(),
    };
    let mut b = base.into_builder();
    if let Some(lossless) = o.bool("lossless")? {
        b = b.reversible(lossless);
    }
    if let Some(style) = block_style(o)? {
        b = b.block_style(style);
    }
    if let Some(sets) = o.choice("htSets", &["single", "multiple"])? {
        b = b.ht_sets(if sets == "multiple" {
            HtSets::Multiple
        } else {
            HtSets::Single
        });
    }
    if let Some(levels) = o.integer("levels", 0, 32)? {
        b = b.levels(levels as u8);
    }
    if let Some(size) = o.tuple("codeBlocks", 2, 4, 1024)? {
        b = b.code_blocks(size[0] as u32, size[1] as u32);
    }
    if let Some(precincts) = precincts(o)? {
        b = b.precincts(&precincts);
    }
    if let Some(quantisation) = quantisation(o)? {
        b = b.quantisation(quantisation);
    }
    if let Some(name) = o.choice("progression", js::PROGRESSIONS)? {
        b = b.progression(js::progression(&name));
    }
    if let Some(changes) = o.array("progressionChanges")? {
        let name = o.name("progressionChanges");
        let changes = changes
            .iter()
            .enumerate()
            .map(|(i, v)| progression_change(v, &format!("{name}[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        b = b.progression_changes(&changes);
    }
    if let Some(rate) = o.number("rate")? {
        b = b.rate(rate);
    }
    if let Some(layers) = o.array("layers")? {
        let name = o.name("layers");
        let layers = layers
            .iter()
            .enumerate()
            .map(|(i, v)| layer(v, &format!("{name}[{i}]")))
            .collect::<Result<Vec<_>, _>>()?;
        b = b.layers(&layers);
    }
    if let Some(t) = o.object("tiles", &["width", "height", "x0", "y0"])? {
        let max = u64::from(u32::MAX);
        let tiles = Tiles::new(
            t.required("width", 1, max)? as u32,
            t.required("height", 1, max)? as u32,
        )
        .offset(
            t.integer("x0", 0, max)?.unwrap_or(0) as u32,
            t.integer("y0", 0, max)?.unwrap_or(0) as u32,
        );
        b = b.tiles(tiles);
    }
    if let Some(parts) = o.choice("tileParts", &["one", "resolutions", "layers", "components"])? {
        b = b.tile_parts(match parts.as_str() {
            "resolutions" => TileParts::Resolutions,
            "layers" => TileParts::Layers,
            "components" => TileParts::Components,
            _ => TileParts::One,
        });
    }
    if let Some(allocation) = o.choice("tileAllocation", &["global", "perTile"])? {
        b = b.tile_allocation(if allocation == "perTile" {
            TileAllocation::PerTile
        } else {
            TileAllocation::Global
        });
    }
    if let Some(mct) = o.bool("colourTransform")? {
        b = b.colour_transform(Some(mct));
    }
    if let Some(components) = o.array("componentParams")? {
        let name = o.name("componentParams");
        for (i, v) in components.iter().enumerate() {
            let (component, params) = component_params(v, &format!("{name}[{i}]"))?;
            b = b.component(component, params);
        }
    }
    let names = o.choices("markers", MARKERS)?;
    let lengths = o.bool("packetLengths")?;
    if names.is_some() || lengths.is_some() {
        let mut markers = bits(names.as_deref().unwrap_or_default(), MARKERS);
        // `packetLengths` says whether there are PLT marker segments,
        // whatever `markers` names.
        if let Some(on) = lengths {
            markers = with(markers, Markers::PLT.bits(), on);
        }
        let Some(markers) = Markers::from_bits(markers) else {
            unreachable!("each of MARKERS names a flag's bit")
        };
        b = b.markers(markers);
    }
    if let Some(profile) = o.choice("profile", &["unrestricted", "profile0", "profile1"])? {
        b = b.profile(match profile.as_str() {
            "profile0" => Profile::Zero,
            "profile1" => Profile::One,
            _ => Profile::Unrestricted,
        });
    }
    if let Some(roi) = roi(o)? {
        b = b.roi(roi);
    }
    if let Some(content) = o.choice("content", &["colour", "data", "normal"])? {
        b = b.content(match content.as_str() {
            "data" => Content::Data,
            "normal" => Content::Normal,
            _ => Content::Colour,
        });
    }
    if let Some(w) = o.value("weighting")? {
        let name = o.name("weighting");
        let weighting = match (w.as_string().as_deref(), w.as_f64()) {
            (Some("off"), _) => Weighting::Off,
            (Some("chroma"), _) => Weighting::Chroma,
            (Some("near"), _) => Weighting::NEAR,
            (_, Some(texels)) => Weighting::Distance(texels as f32),
            _ => {
                return Err(js::type_error(&format!(
                    "{name} must be \"off\", \"chroma\", \"near\" or texels per degree"
                )));
            }
        };
        b = b.weighting(weighting);
    }
    if let Some(strength) = o.number("weightingStrength")? {
        b = b.weighting_strength(strength);
    }
    if let Some(weight) = o.number("alphaWeight")? {
        b = b.alpha_weight(weight);
    }
    if let Some(cap) = o.number("qualityCap")? {
        b = b.quality_cap(Some(cap));
    }
    if let Some(size) = o.tuple("resize", 2, 1, u64::from(u32::MAX))? {
        b = b.resize(size[0] as u32, size[1] as u32);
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
    if let Some(comments) = o.array("comments")? {
        let name = o.name("comments");
        for (i, c) in comments.iter().enumerate() {
            if let Some(text) = c.as_string() {
                b = b.comment(&text);
            } else if let Some(bytes) = c.dyn_ref::<Uint8Array>() {
                b = b.binary_comment(&bytes.to_vec());
            } else {
                return Err(js::type_error(&format!(
                    "{name}[{i}] must be a string or a Uint8Array"
                )));
            }
        }
    }
    if let Some(offsets) = o.pairs("registration", 0, u64::from(u16::MAX))? {
        let offsets: Vec<(u16, u16)> = offsets.iter().map(|&(x, y)| (x as u16, y as u16)).collect();
        b = b.registration(&offsets);
    }
    if let Some(jp2) = jp2(o)? {
        b = b.jp2(jp2);
    }
    b.build().map_err(js::thrown)
}

/// One component of a planar image, read from JavaScript.
struct Planar {
    samples: Samples,
    width: u32,
    height: u32,
    precision: Option<u64>,
    signed: Option<bool>,
    dx: u8,
    dy: u8,
}

/// An encode's image and parameters, read from JavaScript before any
/// encoder is borrowed: a getter on an option may call the bindings again,
/// and the encoder is not to be borrowed twice.
enum Prepared {
    Pixels {
        params: EncodeParams,
        samples: Samples,
        width: u32,
        height: u32,
        channels: usize,
        precision: Option<u64>,
    },
    Components {
        params: EncodeParams,
        width: u32,
        height: u32,
        x0: u32,
        y0: u32,
        components: Vec<Planar>,
    },
}

impl Prepared {
    /// An image of interleaved samples, and its options.
    fn pixels(
        pixels: &JsValue,
        width: u32,
        height: u32,
        options: JsValue,
    ) -> Result<Self, JsValue> {
        let o = Options::new(options, "options", ENCODE_KEYS)?;
        let samples = Samples::read(pixels, "pixels", false)?;
        let channels = channels(samples.len(), width, height)?;
        let precision = o.integer("precision", 1, 16)?;
        if precision.is_some() && matches!(samples, Samples::U8(_)) {
            return Err(js::type_error(
                "options.precision is for a Uint16Array's samples",
            ));
        }
        Ok(Self::Pixels {
            params: params(&o)?,
            samples,
            width,
            height,
            channels,
            precision,
        })
    }

    /// A planar image, and its options.
    fn components(image: JsValue, options: JsValue) -> Result<Self, JsValue> {
        const KEYS: &[&str] = &["data", "width", "height", "precision", "signed", "dx", "dy"];
        let keys: Vec<&str> = ENCODE_KEYS
            .iter()
            .copied()
            .filter(|&k| k != "precision")
            .collect();
        let o = Options::new(options, "options", &keys)?;
        let image = Options::new(
            image,
            "image",
            &["width", "height", "x0", "y0", "components"],
        )?;
        let max = u64::from(u32::MAX);
        let width = image.required("width", 1, max)? as u32;
        let height = image.required("height", 1, max)? as u32;
        let x0 = image.integer("x0", 0, max)?.unwrap_or(0) as u32;
        let y0 = image.integer("y0", 0, max)?.unwrap_or(0) as u32;
        let list = image
            .array("components")?
            .ok_or_else(|| js::type_error("image.components must be given"))?;
        let mut components = Vec::new();
        for (i, v) in list.iter().enumerate() {
            let name = format!("image.components[{i}]");
            let c = Options::new(v, &name, KEYS)?;
            let data = c
                .value("data")?
                .ok_or_else(|| js::type_error(&format!("{name}.data must be given")))?;
            let samples = Samples::read(&data, &format!("{name}.data"), true)?;
            let w = c.required("width", 1, max)? as u32;
            let h = c.required("height", 1, max)? as u32;
            if (w as usize).checked_mul(h as usize) != Some(samples.len()) {
                return Err(js::range_error(&format!(
                    "{name}.data holds {} samples, not {w} × {h}",
                    samples.len()
                )));
            }
            components.push(Planar {
                samples,
                width: w,
                height: h,
                precision: c.integer("precision", 1, 38)?,
                signed: c.bool("signed")?,
                dx: c.integer("dx", 1, 255)?.unwrap_or(1) as u8,
                dy: c.integer("dy", 1, 255)?.unwrap_or(1) as u8,
            });
        }
        Ok(Self::Components {
            params: params(&o)?,
            width,
            height,
            x0,
            y0,
            components,
        })
    }
}

/// An encoder, which keeps memory and tables from one encode for the next.
///
/// Encodes of one image after another go faster through one encoder than
/// through a new one each.
#[wasm_bindgen]
#[derive(Debug, Default)]
pub struct Encoder {
    inner: Option<pnj2k::Encoder>,
}

impl Encoder {
    /// The encoder, set to `params`.
    fn with(&mut self, params: EncodeParams) -> &mut pnj2k::Encoder {
        let encoder = match self.inner.take() {
            Some(mut encoder) => {
                encoder.set_params(params);
                encoder
            }
            None => pnj2k::Encoder::new(params),
        };
        self.inner.insert(encoder)
    }

    /// Encodes what `prepared` holds, reading nothing of JavaScript's.
    fn run(&mut self, prepared: Prepared) -> Result<Vec<u8>, JsValue> {
        let encoded = match prepared {
            Prepared::Pixels {
                params,
                samples,
                width,
                height,
                channels,
                precision,
            } => {
                let stride = channels * width as usize;
                let encoder = self.with(params);
                match &samples {
                    Samples::U16(v) => {
                        let mut image = ImageRef16::new(v, width, height, stride, channels as u8);
                        if let Some(bits) = precision {
                            image = image.precision(bits as u8);
                        }
                        encoder.encode(&image)
                    }
                    Samples::U8(v) => {
                        encoder.encode(&ImageRef::new(v, width, height, stride, channels as u8))
                    }
                    Samples::I32(_) | Samples::I64(_) => unreachable!("read as 8 or 16 bits"),
                }
            }
            Prepared::Components {
                params,
                width,
                height,
                x0,
                y0,
                components,
            } => {
                let refs: Vec<PlaneRef<'_>> = components
                    .iter()
                    .map(|p| {
                        let mut c = PlaneRef::new(
                            p.samples.component(),
                            p.width,
                            p.height,
                            p.width as usize,
                        );
                        if p.precision.is_some() || p.signed.is_some() {
                            let typed = if matches!(p.samples, Samples::U8(_)) {
                                8
                            } else {
                                16
                            };
                            let bits = p.precision.map_or(typed, |bits| bits as u8);
                            c = c.precision(bits, p.signed.unwrap_or(false));
                        }
                        c.subsampling(p.dx, p.dy)
                    })
                    .collect();
                let image = PlanarImage::new(width, height, &refs).offset(x0, y0);
                self.with(params).encode(&image)
            }
        };
        encoded.map_err(js::thrown)
    }
}

#[wasm_bindgen]
impl Encoder {
    /// An encoder.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Encoder {
        Self::default()
    }

    /// Encodes an image of interleaved samples, as the function `encode`
    /// does.
    ///
    /// # Errors
    ///
    /// As `encode`.
    pub fn encode(
        &mut self,
        pixels: &Pixels,
        width: u32,
        height: u32,
        options: Option<EncodeOptions>,
    ) -> Result<Vec<u8>, JsValue> {
        let options = options.map_or(JsValue::UNDEFINED, Into::into);
        self.run(Prepared::pixels(pixels, width, height, options)?)
    }

    /// Encodes an image of separate components, as the function
    /// `encodeComponents` does.
    ///
    /// # Errors
    ///
    /// As `encodeComponents`.
    #[wasm_bindgen(js_name = encodeComponents)]
    pub fn encode_components(
        &mut self,
        image: ComponentImage,
        options: Option<EncodeOptions>,
    ) -> Result<Vec<u8>, JsValue> {
        let options = options.map_or(JsValue::UNDEFINED, Into::into);
        self.run(Prepared::components(image.into(), options)?)
    }
}

thread_local! {
    /// The encoder of [`encode`]'s and [`encode_components`]' calls.
    static ENCODER: RefCell<Encoder> = RefCell::new(Encoder::default());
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
/// image can be encoded with, or that this one cannot, `"invalidImage"` for
/// an image the encoder cannot take, and `"limitExceeded"` for parameters
/// that ask more memory or work than the image allows; a `TypeError` or
/// `RangeError` for pixels or an option of the wrong type or out of
/// range.
#[wasm_bindgen]
pub fn encode(
    pixels: &Pixels,
    width: u32,
    height: u32,
    options: Option<EncodeOptions>,
) -> Result<Vec<u8>, JsValue> {
    let options = options.map_or(JsValue::UNDEFINED, Into::into);
    let prepared = Prepared::pixels(pixels, width, height, options)?;
    ENCODER.with_borrow_mut(|e| e.run(prepared))
}

/// Encodes an image of separate components, each at its own size,
/// precision, signedness and subsampling, into a JPEG 2000 codestream.
///
/// `image` is the reference grid's size and offset, and its components,
/// each `width × height` samples row after row: 8-bit ones in a
/// `Uint8Array`, 16-bit in a `Uint16Array`, up to 32 bits in an
/// `Int32Array` and up to 38 in a `BigInt64Array`. Planar images are not
/// resized or filled under alpha, and keep an opaque alpha.
///
/// # Errors
///
/// As `encode`.
#[wasm_bindgen(js_name = encodeComponents)]
pub fn encode_components(
    image: ComponentImage,
    options: Option<EncodeOptions>,
) -> Result<Vec<u8>, JsValue> {
    let options = options.map_or(JsValue::UNDEFINED, Into::into);
    let prepared = Prepared::components(image.into(), options)?;
    ENCODER.with_borrow_mut(|e| e.run(prepared))
}

/// Resizes an image of interleaved 8-bit samples to `newWidth` by
/// `newHeight`.
///
/// The resize is the one an encode asked to resize does: colour averaged
/// in linear light, a normal map's vectors renormalised, data averaged as
/// it is, by `options.content`.
///
/// # Errors
///
/// Throws a `Pnj2kError` with code `"invalidImage"` for an image the
/// encoder cannot take and `"invalidParameter"` for a size it cannot; a `TypeError` or `RangeError` for pixels
/// or an option of the wrong type or out of range.
#[wasm_bindgen]
pub fn resize(
    pixels: &Pixels8,
    width: u32,
    height: u32,
    #[wasm_bindgen(js_name = newWidth)] new_width: u32,
    #[wasm_bindgen(js_name = newHeight)] new_height: u32,
    options: Option<ResizeOptions>,
) -> Result<Uint8ClampedArray, JsValue> {
    let o = Options::new(
        options.map_or(JsValue::UNDEFINED, Into::into),
        "options",
        &["content"],
    )?;
    let content = match o
        .choice("content", &["colour", "data", "normal"])?
        .as_deref()
    {
        Some("data") => Content::Data,
        Some("normal") => Content::Normal,
        _ => Content::Colour,
    };
    let Samples::U8(samples) = Samples::read(pixels, "pixels", false)? else {
        return Err(js::type_error(
            "pixels must be a Uint8Array or a Uint8ClampedArray: a resize is of 8-bit samples",
        ));
    };
    let channels = channels(samples.len(), width, height)?;
    let image = ImageRef::new(
        &samples,
        width,
        height,
        channels * width as usize,
        channels as u8,
    );
    let resized =
        pnj2k::encode::resize(&image, new_width, new_height, content).map_err(js::thrown)?;
    Ok(Uint8ClampedArray::from(resized.as_slice()))
}
