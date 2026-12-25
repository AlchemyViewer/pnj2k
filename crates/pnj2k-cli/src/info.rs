//! `pnj2k info`: what a JPEG 2000 file holds, as text or JSON.

use std::fmt::{Display, Write};
use std::path::{Path, PathBuf};

use pnj2k::{
    Codestream, Comment, Component, Info, MarkerCount, Mode,
    decode::Reach,
    jp2::{ChannelDefinition, Colour, Jp2Header, Resolution},
};

use crate::failure::{Failure, print, println};
use crate::json::Value;
use crate::layers::layer_ends;
use crate::scan::{self, BLOCK_STYLES, Scan};

/// Arguments of `pnj2k info`.
#[derive(clap::Args)]
pub(crate) struct InfoArgs {
    /// The JPEG 2000 codestreams or JP2 files to describe.
    #[arg(required = true, value_name = "FILE")]
    files: Vec<PathBuf>,
    /// Fail at the first departure from the standard, rather than working
    /// around it and reporting a warning.
    #[arg(long)]
    strict: bool,
    /// Print JSON rather than text.
    #[arg(long)]
    json: bool,
    /// Also find where each quality layer ends: the shortest prefix that
    /// holds it whole at full size. It reads the packet headers once.
    #[arg(long)]
    layer_ends: bool,
}

/// What `info` reports of one file.
struct Facts {
    bytes: usize,
    mode: Mode,
    info: Info,
    components: Vec<Component>,
    min_levels: u8,
    scan: Scan,
    /// The markers the parse met outside packet data
    /// ([`Codestream::markers`]).
    markers: Vec<MarkerCount>,
    comments: Vec<Comment>,
    jp2: Option<Jp2Header>,
    reach: Reach,
    warnings: Vec<String>,
    layer_ends: Option<Vec<u64>>,
}

/// Runs `pnj2k info`: describes each file in turn, and fails once all are
/// described if any could not be.
pub(crate) fn run(args: &InfoArgs) -> Result<(), Failure> {
    let mode = if args.strict {
        Mode::Strict
    } else {
        Mode::Lenient
    };
    let mut failed = false;
    let mut printed = false;
    let mut entries = Vec::new();
    for path in &args.files {
        let facts = gather(path, mode, args.layer_ends);
        if let Err(message) = &facts {
            eprintln!("error: {}: {message}", path.display());
            failed = true;
        }
        if args.json {
            entries.push(json(path, &facts));
        } else if let Ok(facts) = &facts {
            if printed {
                println("")?;
            }
            print(text(path, facts))?;
            printed = true;
        }
    }
    if args.json {
        print(Value::Array(entries).to_pretty())?;
    }
    if failed {
        Err(Failure::Reported)
    } else {
        Ok(())
    }
}

/// Reads and parses the file at `path`.
fn gather(path: &Path, mode: Mode, want_ends: bool) -> Result<Facts, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
    facts(&data, mode, want_ends)
}

/// Parses `data`.
fn facts(data: &[u8], mode: Mode, want_ends: bool) -> Result<Facts, String> {
    let cs = Codestream::parse(data, mode).map_err(|e| format!("cannot parse: {e}"))?;
    let reach = cs
        .reach(data)
        .map_err(|e| format!("cannot read the packet headers: {e}"))?;
    let components = cs.components().to_vec();
    let markers = cs
        .markers(data)
        .map_err(|e| format!("cannot list the markers: {e}"))?;
    Ok(Facts {
        bytes: data.len(),
        mode: cs.mode(),
        info: cs.info(),
        min_levels: cs.max_reduce(),
        scan: scan::scan(data, components.len()),
        markers,
        components,
        comments: cs.comments().to_vec(),
        jp2: cs.jp2_header().cloned(),
        reach,
        warnings: cs.warnings().iter().map(ToString::to_string).collect(),
        layer_ends: want_ends.then(|| layer_ends(data)),
    })
}

/// SOT marker's code (T.800 Table A.2).
const SOT: u16 = 0xFF90;

/// COC marker's code (T.800 Table A.2).
const COC: u16 = 0xFF53;

impl Facts {
    /// The tile-parts the parse met: its SOT markers.
    fn tile_parts(&self) -> u32 {
        self.markers
            .iter()
            .find(|m| m.code == SOT)
            .map_or(0, |m| m.count)
    }

    /// Whether the parse met a COC marker segment, in the main header or
    /// a tile-part header.
    fn has_coc(&self) -> bool {
        self.markers.iter().any(|m| m.code == COC)
    }
}

/// What the capabilities field (Rsiz) says.
fn profile_name(rsiz: u16) -> &'static str {
    match rsiz {
        0 => "Part 1, no restrictions",
        1 => "Profile 0",
        2 => "Profile 1",
        r if r & 0x8000 != 0 => "Part 2 extensions",
        r if r & 0x4000 != 0 => "HTJ2K",
        _ => "another profile",
    }
}

/// T.814 Tables A.3 and A.4's mixed code-blocks: the bit beside HT's in a
/// code-block style, which a decode reads and an encode never sets, so it
/// has no `BlockStyle` flag and no name `encode --block-style` takes.
const MIXED: u8 = 0x80;

/// The names of the code-block style flags set in `style`, the shared
/// table's (`scan::BLOCK_STYLES`) and then "mixed".
fn block_style_names(style: u8) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = BLOCK_STYLES
        .iter()
        .filter(|(flag, _)| style & flag.bits() != 0)
        .map(|&(_, name)| name)
        .collect();
    if style & MIXED != 0 {
        names.push("mixed");
    }
    names
}

/// The quantisation style's name.
fn quantisation_name(style: u8) -> &'static str {
    match style {
        0 => "none",
        1 => "derived",
        2 => "expounded",
        _ => "unknown",
    }
}

/// An enumerated colour space's name.
fn colour_space_name(space: u32) -> Option<&'static str> {
    match space {
        16 => Some("sRGB"),
        17 => Some("greyscale"),
        18 => Some("sYCC"),
        _ => None,
    }
}

/// A side of the image after discarding `reduce` levels: the reference
/// grid's span from `offset` to `offset + len`, halved `reduce` times.
fn reduced(offset: u32, len: u32, reduce: u8) -> u64 {
    let d = 1u64 << reduce.min(32);
    let (start, end) = (u64::from(offset), u64::from(offset) + u64::from(len));
    end.div_ceil(d) - start.div_ceil(d)
}

/// The reach's complete layers for each number of discarded levels.
fn reach_layers(reach: &Reach) -> Vec<u16> {
    reach.layers_by_reduce().map(|(_, layers)| layers).collect()
}

/// Component `c`'s decomposition levels in the main header: those of a
/// COC marker segment the walk read for it, or else COD's, where no COC
/// the walk missed can give it others: where the walk read the whole main
/// header, and so every COC it holds, or where the parse met no COC at
/// all. `None` where neither.
fn component_levels(f: &Facts, c: usize) -> Option<u8> {
    match f.scan.component_levels.get(c).copied().flatten() {
        Some(levels) => Some(levels),
        None => (f.scan.whole_main_header || !f.has_coc()).then_some(f.info.levels),
    }
}

/// The packet markers, SOP and EPH, that the main header's coding style
/// or a tile-part header's asks for.
fn packet_markers(f: &Facts) -> (bool, bool) {
    (f.info.sop || f.scan.sop, f.info.eph || f.scan.eph)
}

// Text.

/// Where values start, past the indent and the label.
const LABEL: usize = 20;

/// Writes a line of a label and a value.
fn line(out: &mut String, indent: usize, label: &str, value: impl Display) {
    let width = LABEL.saturating_sub(indent);
    let start = out.len();
    let _ = write!(out, "{:indent$}{label:<width$}{value}", "");
    let end = start + out[start..].trim_end().len();
    out.truncate(end);
    out.push('\n');
}

/// `n` and `word`, plural unless `n` is 1.
pub(crate) fn count(n: impl Into<u64>, word: &str) -> String {
    match n.into() {
        1 => format!("1 {word}"),
        n => format!("{n} {word}s"),
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The text `info` prints for one file.
fn text(path: &Path, f: &Facts) -> String {
    let i = &f.info;
    let mut out = format!("{}\n", path.display());
    let o = &mut out;
    line(
        o,
        2,
        "container",
        format_args!(
            "{}, {} bytes, parsed in {} mode",
            match &f.jp2 {
                Some(h) if h.jph => "JPH",
                Some(_) => "JP2",
                None => "raw codestream",
            },
            f.bytes,
            if f.mode == Mode::Strict {
                "strict"
            } else {
                "lenient"
            }
        ),
    );
    line(
        o,
        2,
        "image",
        format_args!(
            "{}x{} at ({}, {})",
            i.width, i.height, i.x_offset, i.y_offset
        ),
    );
    line(
        o,
        2,
        "profile",
        format_args!("{} ({})", i.profile, profile_name(i.profile)),
    );
    if let Some(number) = i.profile_number {
        // The number a PRF marker segment gives, past what Rsiz holds.
        line(o, 2, "profile number", number);
    }
    if let Some(profile) = i.corresponding_profile {
        // The Rsiz of the Part 1 codestream an HTJ2K one corresponds to.
        let name = u16::try_from(profile).map_or("another profile", profile_name);
        line(o, 2, "corresponds to", format_args!("{profile} ({name})"));
    }
    line(o, 2, "components", i.components);
    for (c, comp) in f.components.iter().enumerate() {
        let levels = component_levels(f, c).map_or_else(
            || ", levels unknown".to_owned(),
            |l| format!(", {}", count(l, "level")),
        );
        line(
            o,
            4,
            &c.to_string(),
            format_args!(
                "{} bits, {}, {}x{} sub-sampling{levels}",
                comp.precision,
                if comp.signed { "signed" } else { "unsigned" },
                comp.dx,
                comp.dy
            ),
        );
    }
    line(
        o,
        2,
        "tiles",
        format_args!(
            "{} of {}x{}, in {}",
            i.tiles,
            i.tile_width,
            i.tile_height,
            count(f.tile_parts(), "tile-part"),
        ),
    );
    line(
        o,
        2,
        "levels",
        format_args!(
            "{}, and at least {} in every tile-component",
            i.levels, f.min_levels
        ),
    );
    line(o, 2, "layers", i.layers);
    line(o, 2, "progression", i.progression);
    let names = block_style_names(i.code_block_style);
    let style = if names.is_empty() {
        "no style flags".to_owned()
    } else {
        names.join(", ")
    };
    line(
        o,
        2,
        "code-blocks",
        format_args!("{}x{}, {style}", i.code_block_width, i.code_block_height),
    );
    let precincts = match i.precincts() {
        [] => "maximal".to_owned(),
        p => p
            .iter()
            .map(|&(w, h)| format!("{}x{}", 1u32 << w, 1u32 << h))
            .collect::<Vec<_>>()
            .join(" "),
    };
    line(o, 2, "precincts", precincts);
    line(
        o,
        2,
        "wavelet",
        if i.reversible {
            "5/3 reversible"
        } else {
            "9/7 irreversible"
        },
    );
    line(o, 2, "colour transform", yes_no(i.colour_transform));
    let quantisation = f.scan.quantisation.map_or_else(
        || "unknown".to_owned(),
        |q| {
            let style = match q.style {
                0 => "none".to_owned(),
                s => format!("scalar {}", quantisation_name(s)),
            };
            format!("{style}, {}", count(q.guard_bits, "guard bit"))
        },
    );
    line(o, 2, "quantisation", quantisation);
    let (sop, eph) = packet_markers(f);
    line(
        o,
        2,
        "packet markers",
        format_args!("SOP {}, EPH {}", yes_no(sop), yes_no(eph)),
    );
    let markers: Vec<String> = f
        .markers
        .iter()
        .map(|m| match m.count {
            1 => scan::marker_name(m.code),
            n => format!("{}({n})", scan::marker_name(m.code)),
        })
        .collect();
    line(o, 2, "markers", markers.join(" "));
    for c in &f.comments {
        let value = match c.text() {
            Some(t) => format!("{t:?}"),
            None => format!("{} bytes, registration {}", c.data.len(), c.registration),
        };
        line(o, 2, "comment", value);
    }
    if let Some(h) = &f.jp2 {
        text_jp2(o, h);
    }
    line(
        o,
        2,
        "reach",
        if f.reach.is_complete() {
            "complete"
        } else {
            "partial"
        },
    );
    for (r, layers) in reach_layers(&f.reach).into_iter().enumerate() {
        let r8 = r as u8;
        line(
            o,
            4,
            &format!("reduce {r}"),
            format_args!(
                "{}, {}x{}",
                count(layers, "layer"),
                reduced(i.x_offset, i.width, r8),
                reduced(i.y_offset, i.height, r8)
            ),
        );
    }
    if let Some(ends) = &f.layer_ends {
        line(
            o,
            2,
            "layer ends",
            if ends.is_empty() { "none" } else { "" },
        );
        for (k, end) in ends.iter().enumerate() {
            line(o, 4, &(k + 1).to_string(), end);
        }
    }
    match f.warnings.split_first() {
        None => line(o, 2, "warnings", "none"),
        Some((first, rest)) => {
            line(o, 2, "warnings", first);
            for w in rest {
                line(o, 2, "", w);
            }
        }
    }
    out
}

/// The JP2 header's lines.
fn text_jp2(o: &mut String, h: &Jp2Header) {
    line(
        o,
        2,
        "jp2 header",
        format_args!(
            "{}x{}, {}",
            h.width,
            h.height,
            count(h.components, "component")
        ),
    );
    line(o, 4, "bits", jp2_bits(h));
    if h.compression != 7 {
        line(o, 4, "compression", format_args!("type {}", h.compression));
    }
    if h.colourspace_unknown {
        line(o, 4, "colour space", "unknown (UnkC)");
    }
    if h.intellectual_property {
        line(o, 4, "rights", "intellectual property box (IPR)");
    }
    // A reader uses the first colour specification and ignores the rest.
    for (i, c) in h.colour.iter().enumerate() {
        let value = match c {
            Colour::Enumerated(space) => match colour_space_name(*space) {
                Some(name) => format!("enumerated {space} ({name})"),
                None => format!("enumerated {space}"),
            },
            Colour::Icc(profile) => format!("ICC profile, {} bytes", profile.len()),
            Colour::Parameterised {
                primaries,
                transfer,
                matrix,
                full_range,
            } => format!(
                "parameterised: primaries {primaries}, transfer {transfer}, matrix {matrix}, {} \
                 range",
                if *full_range { "full" } else { "narrow" }
            ),
            _ => "unknown".to_owned(),
        };
        let ignored = if i > 0 { ", ignored" } else { "" };
        line(o, 4, "colour", format_args!("{value}{ignored}"));
    }
    for (label, r) in [
        ("capture", &h.capture_resolution),
        ("display", &h.display_resolution),
    ] {
        if let Some(r) = r {
            line(o, 4, label, resolution(r));
        }
    }
    if let Some(p) = &h.palette {
        let columns: Vec<String> = p
            .columns
            .iter()
            .map(|&(bits, signed)| format!("{bits}{}", if signed { "s" } else { "u" }))
            .collect();
        line(
            o,
            4,
            "palette",
            format_args!("{} entries, columns {}", p.entries, columns.join(" ")),
        );
    }
    if !h.mapping.is_empty() {
        let mapping: Vec<String> = h
            .mapping
            .iter()
            .map(|m| match m.palette_column {
                Some(col) => format!("{}:{col}", m.component),
                None => m.component.to_string(),
            })
            .collect();
        line(o, 4, "mapping", mapping.join(" "));
    }
    for d in &h.channels {
        line(o, 4, &format!("channel {}", d.channel), channel_kind(d));
    }
}

/// What a channel definition says a channel is.
fn channel_kind(d: &ChannelDefinition) -> String {
    let kind = match d.kind {
        ChannelDefinition::COLOUR => "colour",
        ChannelDefinition::OPACITY => "opacity",
        ChannelDefinition::PREMULTIPLIED_OPACITY => "premultiplied opacity",
        // A JPH file's colour of the application's own, its association
        // a number the application gives it, 0 and 65535 among them
        // (T.814 D.6.3).
        ChannelDefinition::APPLICATION => {
            return format!("application-defined colour 0x{:04X}", d.association);
        }
        ChannelDefinition::UNSPECIFIED => "unspecified",
        k => return format!("kind {k}{}", association(d.association)),
    };
    format!("{kind}{}", association(d.association))
}

/// The colour a channel definition associates its channel with, as words
/// to follow its kind.
fn association(a: u16) -> String {
    match a {
        ChannelDefinition::WHOLE_IMAGE => " of the whole image".to_owned(),
        ChannelDefinition::NO_ASSOCIATION => String::new(),
        a => format!(" of colour {a}"),
    }
}

/// The image header's bits per component, or the bits per component
/// box's where they differ: precision and `u` or `s` for each.
fn jp2_bits(h: &Jp2Header) -> String {
    if h.bits_per_component != 0xFF {
        let b = h.bits_per_component;
        let sign = if b & 0x80 == 0 { "unsigned" } else { "signed" };
        return format!("{} {sign}", (b & 0x7F) + 1);
    }
    if h.component_bits.is_empty() {
        return "differ, with no bits per component box".to_owned();
    }
    let each: Vec<String> = h
        .component_bits
        .iter()
        .map(|&b| {
            format!(
                "{}{}",
                (b & 0x7F) + 1,
                if b & 0x80 == 0 { "u" } else { "s" }
            )
        })
        .collect();
    format!("per component {}", each.join(" "))
}

/// A resolution in grid points per metre, vertical by horizontal.
fn resolution(r: &Resolution) -> String {
    let axis = |v: Option<f64>| v.map_or_else(|| "?".to_owned(), |v| v.to_string());
    format!(
        "{} by {} grid points per metre",
        axis(r.vertical()),
        axis(r.horizontal())
    )
}

// JSON.

/// The JSON `info` gives for one file.
fn json(path: &Path, facts: &Result<Facts, String>) -> Value {
    let file = ("file", Value::from(path.display().to_string()));
    let f = match facts {
        Ok(f) => f,
        Err(message) => return Value::Object(vec![file, ("error", message.as_str().into())]),
    };
    let i = &f.info;
    let components = f
        .components
        .iter()
        .enumerate()
        .map(|(c, comp)| {
            Value::Object(vec![
                ("precision", comp.precision.into()),
                ("signed", comp.signed.into()),
                ("dx", comp.dx.into()),
                ("dy", comp.dy.into()),
                ("levels", component_levels(f, c).into()),
            ])
        })
        .collect();
    let precincts = match i.precincts() {
        [] => Value::Null,
        p => Value::Array(
            p.iter()
                .map(|&(w, h)| Value::from(vec![1u32 << w, 1u32 << h]))
                .collect(),
        ),
    };
    let (sop, eph) = packet_markers(f);
    let quantisation = f.scan.quantisation.map_or(Value::Null, |q| {
        Value::Object(vec![
            ("style", quantisation_name(q.style).into()),
            ("guard_bits", q.guard_bits.into()),
        ])
    });
    let markers = f
        .markers
        .iter()
        .map(|m| {
            Value::Object(vec![
                ("name", scan::marker_name(m.code).into()),
                ("count", m.count.into()),
            ])
        })
        .collect();
    let comments = f
        .comments
        .iter()
        .map(|c| {
            Value::Object(vec![
                ("registration", c.registration.into()),
                ("length", c.data.len().into()),
                ("text", c.text().map(String::from).into()),
            ])
        })
        .collect();
    Value::Object(vec![
        file,
        (
            "container",
            match &f.jp2 {
                Some(h) if h.jph => "jph",
                Some(_) => "jp2",
                None => "codestream",
            }
            .into(),
        ),
        ("bytes", f.bytes.into()),
        (
            "mode",
            if f.mode == Mode::Strict {
                "strict"
            } else {
                "lenient"
            }
            .into(),
        ),
        ("width", i.width.into()),
        ("height", i.height.into()),
        ("x_offset", i.x_offset.into()),
        ("y_offset", i.y_offset.into()),
        ("profile", i.profile.into()),
        (
            "profile_number",
            i.profile_number.map_or(Value::Null, Value::from),
        ),
        (
            "corresponding_profile",
            i.corresponding_profile.map_or(Value::Null, Value::from),
        ),
        ("components", Value::Array(components)),
        (
            "tiles",
            Value::Object(vec![
                ("count", i.tiles.into()),
                ("width", i.tile_width.into()),
                ("height", i.tile_height.into()),
                ("parts", f.tile_parts().into()),
            ]),
        ),
        ("levels", i.levels.into()),
        ("min_levels", f.min_levels.into()),
        ("layers", i.layers.into()),
        ("progression", i.progression.to_string().into()),
        (
            "code_block",
            Value::Object(vec![
                ("width", i.code_block_width.into()),
                ("height", i.code_block_height.into()),
                ("style", block_style_names(i.code_block_style).into()),
            ]),
        ),
        ("precincts", precincts),
        ("reversible", i.reversible.into()),
        ("colour_transform", i.colour_transform.into()),
        ("quantisation", quantisation),
        ("sop", sop.into()),
        ("eph", eph.into()),
        ("markers", Value::Array(markers)),
        ("comments", Value::Array(comments)),
        ("jp2", f.jp2.as_ref().map_or(Value::Null, json_jp2)),
        (
            "reach",
            Value::Object(vec![
                ("complete", f.reach.is_complete().into()),
                ("layers", reach_layers(&f.reach).into()),
            ]),
        ),
        ("layer_ends", f.layer_ends.clone().into()),
        ("warnings", f.warnings.clone().into()),
    ])
}

/// The JP2 header as JSON.
fn json_jp2(h: &Jp2Header) -> Value {
    let colour = h
        .colour
        .iter()
        .map(|c| match c {
            Colour::Enumerated(space) => Value::Object(vec![
                ("kind", "enumerated".into()),
                ("space", (*space).into()),
            ]),
            Colour::Icc(profile) => Value::Object(vec![
                ("kind", "icc".into()),
                ("length", profile.len().into()),
            ]),
            Colour::Parameterised {
                primaries,
                transfer,
                matrix,
                full_range,
            } => Value::Object(vec![
                ("kind", "parameterised".into()),
                ("primaries", u32::from(*primaries).into()),
                ("transfer", u32::from(*transfer).into()),
                ("matrix", u32::from(*matrix).into()),
                ("full_range", (*full_range).into()),
            ]),
            _ => Value::Object(vec![("kind", "unknown".into())]),
        })
        .collect();
    let palette = h.palette.as_ref().map_or(Value::Null, |p| {
        Value::Object(vec![
            ("entries", p.entries.into()),
            (
                "columns",
                Value::Array(
                    p.columns
                        .iter()
                        .map(|&(precision, signed)| {
                            Value::Object(vec![
                                ("precision", precision.into()),
                                ("signed", signed.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    });
    let mapping = h
        .mapping
        .iter()
        .map(|m| {
            Value::Object(vec![
                ("component", m.component.into()),
                ("palette_column", m.palette_column.into()),
            ])
        })
        .collect();
    let channels = h
        .channels
        .iter()
        .map(|d| {
            Value::Object(vec![
                ("channel", d.channel.into()),
                ("kind", d.kind.into()),
                ("association", d.association.into()),
            ])
        })
        .collect();
    let resolution = |r: &Option<Resolution>| {
        r.as_ref().map_or(Value::Null, |r| {
            Value::Object(vec![
                ("vertical", r.vertical().into()),
                ("horizontal", r.horizontal().into()),
            ])
        })
    };
    Value::Object(vec![
        ("width", h.width.into()),
        ("height", h.height.into()),
        ("components", h.components.into()),
        ("bits_per_component", h.bits_per_component.into()),
        ("compression", h.compression.into()),
        ("colourspace_unknown", h.colourspace_unknown.into()),
        ("intellectual_property", h.intellectual_property.into()),
        ("component_bits", h.component_bits.clone().into()),
        ("colour", Value::Array(colour)),
        ("palette", palette),
        ("mapping", Value::Array(mapping)),
        ("channels", Value::Array(channels)),
        ("capture_resolution", resolution(&h.capture_resolution)),
        ("display_resolution", resolution(&h.display_resolution)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small codestream with a comment and packet lengths.
    fn sample() -> Vec<u8> {
        let pixels: Vec<u8> = (0..24 * 20 * 4).map(|i| (i * 7 % 251) as u8).collect();
        let image = pnj2k::ImageRef::new(&pixels, 24, 20, 24 * 4, 4);
        let params = pnj2k::EncodeParams::second_life()
            .into_builder()
            .comment("sample")
            .markers(pnj2k::encode::Markers::PLT)
            .build()
            .unwrap();
        pnj2k::Encoder::new(params).encode(&image).unwrap()
    }

    /// Describes `data` both ways, in both modes, where it parses.
    fn describe(data: &[u8], want_ends: bool) {
        for mode in [Mode::Lenient, Mode::Strict] {
            let facts = facts(data, mode, want_ends);
            if let Ok(f) = &facts {
                let _ = text(Path::new("x"), f);
            }
            let _ = json(Path::new("x"), &facts).to_pretty();
        }
    }

    /// No damage to a codestream makes `info` panic.
    #[test]
    fn damaged_codestreams_are_described_or_refused() {
        let base = sample();
        for n in 0..=base.len() {
            describe(&base[..n], true);
        }
        for i in 0..base.len() {
            for v in [0x00, 0x01, 0x90, 0xFF] {
                let mut d = base.clone();
                d[i] = v;
                describe(&d, false);
            }
        }
    }

    /// Where a tile-part's length leads to no marker, the parse searches on
    /// and warns, and the tile-parts and markers the report counts are the
    /// parse's own: those of the undamaged file, beside the warning.
    #[test]
    fn a_length_that_leads_to_no_marker_counts_as_the_parse_does() {
        let pixels: Vec<u8> = (0..128 * 96).map(|i| (i * 7 % 251) as u8).collect();
        let image = pnj2k::ImageRef::new(&pixels, 128, 96, 128, 1);
        let params = pnj2k::EncodeParams::builder()
            .tiles(pnj2k::encode::Tiles::new(64, 64))
            .build()
            .unwrap();
        let mut data = pnj2k::Encoder::new(params).encode(&image).unwrap();
        let whole = facts(&data, Mode::Lenient, false).unwrap();
        assert_eq!(whole.tile_parts(), 4);
        let sot = data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
        let psot = u32::from_be_bytes(data[sot + 6..sot + 10].try_into().unwrap());
        data[sot + 6..sot + 10].copy_from_slice(&(psot + 3).to_be_bytes());
        let f = facts(&data, Mode::Lenient, false).unwrap();
        assert_eq!(f.tile_parts(), 4);
        assert_eq!(f.markers, whole.markers);
        let t = text(Path::new("t.j2c"), &f);
        assert!(
            t.contains(
                "  tiles             4 of 64x64, in 4 tile-parts
"
            ),
            "{t}"
        );
        assert!(
            t.contains(
                "SOT(4) SOD(4) EOC
"
            ),
            "{t}"
        );
        assert!(
            t.contains(&format!("the tile-part at byte {sot} has a length")),
            "{t}"
        );
        let j = json(Path::new("t.j2c"), &Ok(f)).to_pretty();
        assert!(j.contains("\"parts\": 4"), "{j}");
        assert!(!j.contains("markers_stopped"), "{j}");
    }

    /// Where the walk stops before the main header's COD, at a segment
    /// whose length leads to no marker and which the parse searches past,
    /// the code-block style, precincts and packet markers are those the
    /// parse read, as of the undamaged file. The quantisation and each
    /// component's levels, which a COC past the stop gives one of them,
    /// are unknown, not the walk's defaults for "not found": the text
    /// says "unknown" and the JSON gives `null`. The undamaged file's are
    /// all named.
    #[test]
    fn a_coding_style_past_where_the_walk_stops_is_the_parses() {
        let pixels: Vec<u8> = (0..32 * 32 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let image = pnj2k::ImageRef::new(&pixels, 32, 32, 32 * 3, 3);
        let params = pnj2k::EncodeParams::builder()
            .levels(2)
            .block_style(
                pnj2k::encode::BlockStyle::BYPASS | pnj2k::encode::BlockStyle::SEGMENTATION,
            )
            .precincts(&[(4, 5), (5, 6)])
            .markers(pnj2k::encode::Markers::SOP | pnj2k::encode::Markers::EPH)
            .component(1, pnj2k::encode::ComponentParams::new().levels(1))
            .build()
            .unwrap();
        let whole = pnj2k::Encoder::new(params).encode(&image).unwrap();
        let cod = 4 + usize::from(u16::from_be_bytes([whole[4], whole[5]]));
        assert_eq!(whole[cod..cod + 2], [0xFF, 0x52]);
        // A comment whose length, 6, leaves two of its eight bytes out.
        let mut data = whole.clone();
        let comment = [0xFF, 0x64, 0, 6, 0, 1, b'a', b'b', b'c', b'd'];
        data.splice(cod..cod, comment);
        let f = facts(&data, Mode::Lenient, false).unwrap();
        assert!(!f.scan.whole_main_header);
        assert!(
            f.warnings.iter().any(|w| w.contains("wrong length")),
            "{:?}",
            f.warnings
        );
        let coding = [
            "  code-blocks       64x64, bypass, segmark\n",
            "  precincts         16x32 32x64 32x64\n",
            "  packet markers    SOP yes, EPH yes\n",
        ];
        let t = text(Path::new("d.j2c"), &f);
        for want in coding.iter().chain(&[
            "  quantisation      unknown\n",
            "sub-sampling, levels unknown\n",
        ]) {
            assert!(t.contains(want), "{want:?} in\n{t}");
        }
        let coded = [
            "\"style\": [\"bypass\", \"segmark\"]",
            "\"sop\": true",
            "\"eph\": true",
        ];
        let precincts = Value::from(vec![vec![16u32, 32], vec![32, 64], vec![32, 64]]).to_pretty();
        let v = json(Path::new("d.j2c"), &Ok(f));
        let j = v.to_pretty();
        for want in coded
            .iter()
            .chain(&["\"quantisation\": null", "\"levels\": null"])
        {
            assert!(j.contains(want), "{want:?} in\n{j}");
        }
        assert_eq!(member(&v, "precincts").to_pretty(), precincts);
        let f = facts(&whole, Mode::Lenient, false).unwrap();
        let t = text(Path::new("w.j2c"), &f);
        for want in coding.iter().chain(&[
            "    0               8 bits, unsigned, 1x1 sub-sampling, 2 levels\n",
            "    1               8 bits, unsigned, 1x1 sub-sampling, 1 level\n",
            "    2               8 bits, unsigned, 1x1 sub-sampling, 2 levels\n",
        ]) {
            assert!(t.contains(want), "{want:?} in\n{t}");
        }
        assert!(!t.contains("unknown"), "{t}");
        let v = json(Path::new("w.j2c"), &Ok(f));
        let j = v.to_pretty();
        for want in coded.iter().chain(&["\"levels\": 1", "\"guard_bits\""]) {
            assert!(j.contains(want), "{want:?} in\n{j}");
        }
        for absent in ["\"levels\": null", "\"quantisation\": null"] {
            assert!(!j.contains(absent), "{absent:?} in\n{j}");
        }
        assert_eq!(member(&v, "precincts").to_pretty(), precincts);
    }

    /// Where the walk stops before the main header's COD and the parse
    /// met no COC, every component's levels are COD's, as the parse read
    /// them: no COC past the stop can give one of them others.
    #[test]
    fn levels_past_where_the_walk_stops_are_cods_without_a_coc() {
        let pixels: Vec<u8> = (0..32 * 32).map(|i| (i * 7 % 251) as u8).collect();
        let image = pnj2k::ImageRef::new(&pixels, 32, 32, 32, 1);
        let params = pnj2k::EncodeParams::builder().levels(3).build().unwrap();
        let mut data = pnj2k::Encoder::new(params).encode(&image).unwrap();
        let cod = 4 + usize::from(u16::from_be_bytes([data[4], data[5]]));
        // A comment whose length, 6, leaves two of its eight bytes out.
        let comment = [0xFF, 0x64, 0, 6, 0, 1, b'a', b'b', b'c', b'd'];
        data.splice(cod..cod, comment);
        let f = facts(&data, Mode::Lenient, false).unwrap();
        assert!(!f.scan.whole_main_header && !f.has_coc());
        let t = text(Path::new("d.j2c"), &f);
        assert!(t.contains("sub-sampling, 3 levels\n"), "{t}");
        assert!(t.contains("  quantisation      unknown\n"), "{t}");
    }

    /// The member `name` of the object `v`.
    fn member<'a>(v: &'a Value, name: &str) -> &'a Value {
        match v {
            Value::Object(fields) => &fields.iter().find(|(k, _)| *k == name).unwrap().1,
            _ => panic!("not an object"),
        }
    }

    /// The member names of the README's table that follows the line
    /// holding `anchor`, in order: each row's first cell, split at commas.
    fn readme_members(anchor: &str) -> Vec<String> {
        let readme = include_str!("../README.md");
        let start = readme.find(anchor).expect(anchor);
        readme[start..]
            .lines()
            .skip_while(|l| !l.starts_with('|'))
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .flat_map(|row| {
                row.split('|')
                    .nth(1)
                    .unwrap_or_default()
                    .split(',')
                    .map(|m| m.trim().trim_matches('`').to_owned())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// An object's keys, in order.
    fn keys(v: &Value) -> Vec<String> {
        match v {
            Value::Object(fields) => fields.iter().map(|(k, _)| (*k).to_owned()).collect(),
            _ => Vec::new(),
        }
    }

    /// The README's tables of the JSON members, top level and the `jp2`
    /// object's, name every member `json` writes, in its order, and the
    /// `container` row names each value it takes, a JPH file's among them.
    #[test]
    fn the_readme_describes_the_json_info_writes() {
        let pixels = vec![128u8; 16 * 16];
        let image = pnj2k::ImageRef::new(&pixels, 16, 16, 16, 1);
        let readme = include_str!("../README.md");
        let row = readme
            .lines()
            .find(|l| l.starts_with("| `container` |"))
            .unwrap();
        for (jp2, ht) in [(false, false), (true, false), (true, true)] {
            let mut p = pnj2k::EncodeParams::builder();
            if jp2 {
                p = p.jp2(pnj2k::jp2::Jp2::new());
            }
            if ht {
                p = p.block_style(pnj2k::encode::BlockStyle::HT);
            }
            let data = pnj2k::Encoder::new(p.build().unwrap())
                .encode(&image)
                .unwrap();
            let v = json(Path::new("f"), &facts(&data, Mode::Lenient, false));
            let Value::Object(fields) = &v else {
                panic!("not an object");
            };
            assert_eq!(keys(&v), readme_members("these members, in this order:"));
            let field = |name: &str| &fields.iter().find(|(k, _)| *k == name).unwrap().1;
            let Value::String(container) = field("container") else {
                panic!("no container");
            };
            assert!(
                row.contains(&format!("`\"{container}\"`")),
                "{container} in {row}"
            );
            if jp2 {
                assert_eq!(
                    keys(field("jp2")),
                    readme_members("The `jp2` object has these members:")
                );
            }
        }
    }

    /// A JPH file's channel of an application-defined colour (T.814 D.6.3)
    /// is named so, its association, a number the application gives it,
    /// in hexadecimal; the kinds of T.800 Table I.16 keep their words.
    #[test]
    fn channel_kinds_are_named() {
        let def = ChannelDefinition::new;
        let cases = [
            (def(3, 3, 0x476C), "application-defined colour 0x476C"),
            (def(3, 3, 0), "application-defined colour 0x0000"),
            (def(3, 1, 0), "opacity of the whole image"),
            (def(3, 2, 2), "premultiplied opacity of colour 2"),
            (def(0, 0, 1), "colour of colour 1"),
            (def(3, 65535, 65535), "unspecified"),
            (def(3, 7, 65535), "kind 7"),
        ];
        for (d, want) in cases {
            assert_eq!(channel_kind(&d), want);
        }
    }

    #[test]
    fn the_sample_is_described() {
        let f = facts(&sample(), Mode::Strict, true).unwrap();
        let t = text(Path::new("s.j2c"), &f);
        assert!(
            t.contains("  markers           SOC SIZ COD QCD COM SOT PLT SOD EOC\n"),
            "{t}"
        );
        assert!(t.contains("  comment           \"sample\"\n"), "{t}");
        assert_eq!(
            f.layer_ends.map(|e| e.len()),
            Some(usize::from(f.info.layers))
        );
    }
}
