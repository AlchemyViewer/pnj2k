//! The codestream and JP2 parameters an encode takes past its preset, read
//! from their structs into an `EncodeParamsBuilder`.

use pnj2k::{
    Progression,
    encode::{
        BlockStyle, ComponentParams, EncodeParamsBuilder, HtSets, Layer, Markers, Profile,
        ProgressionChange, Quantisation, QuantisationStyle, Roi, TileAllocation, TileParts, Tiles,
    },
    jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2, Palette, Resolution},
};

use crate::ffi::{Fail, arg, bytes, elements, read_array, read_in};
use crate::types::{
    PNJ2K_COMP_BLOCK_STYLE, PNJ2K_COMP_CODE_BLOCKS, PNJ2K_COMP_LEVELS, PNJ2K_COMP_PRECINCTS,
    PNJ2K_COMP_QUANTISATION, PNJ2K_COMP_REVERSIBLE, PNJ2K_CS_ALPHA_WEIGHT, PNJ2K_CS_BLOCK_STYLE,
    PNJ2K_CS_CODE_BLOCKS, PNJ2K_CS_COLOUR_TRANSFORM, PNJ2K_CS_COMMENTS, PNJ2K_CS_COMPONENTS,
    PNJ2K_CS_DROP_OPAQUE_ALPHA, PNJ2K_CS_GUARD_BITS, PNJ2K_CS_HT_SETS, PNJ2K_CS_LAYERS,
    PNJ2K_CS_LEVELS, PNJ2K_CS_MARKERS, PNJ2K_CS_PRECINCTS, PNJ2K_CS_PROFILE, PNJ2K_CS_PROGRESSION,
    PNJ2K_CS_PROGRESSION_CHANGES, PNJ2K_CS_QUANTISATION_STYLE, PNJ2K_CS_REGISTRATION, PNJ2K_CS_ROI,
    PNJ2K_CS_STEP, PNJ2K_CS_TILE_ALLOCATION, PNJ2K_CS_TILE_PARTS, PNJ2K_CS_TILES,
    PNJ2K_CS_WEIGHTING_STRENGTH, PNJ2K_JP2_COLOURSPACE_UNKNOWN, PNJ2K_MARKER_EPH, PNJ2K_MARKER_PLM,
    PNJ2K_MARKER_PLT, PNJ2K_MARKER_PPM, PNJ2K_MARKER_PPT, PNJ2K_MARKER_SOP, PNJ2K_MARKER_TLM,
    pnj2k_codestream_params, pnj2k_component_params, pnj2k_jp2_params, pnj2k_resolution, pnj2k_roi,
};

/// The `pnj2k_progression` `v` names.
fn progression(v: u32) -> Result<Progression, Fail> {
    Ok(match v {
        0 => Progression::Lrcp,
        1 => Progression::Rlcp,
        2 => Progression::Rpcl,
        3 => Progression::Pcrl,
        4 => Progression::Cprl,
        p => return Err(arg(format!("progression {p} is not a pnj2k_progression"))),
    })
}

/// The `PNJ2K_BLOCK_*` flags `v` holds.
fn block_style(v: u32) -> Result<BlockStyle, Fail> {
    u8::try_from(v)
        .ok()
        .and_then(BlockStyle::from_bits)
        .ok_or_else(|| {
            arg(format!(
                "block_style {v:#x} has bits no PNJ2K_BLOCK_* flag names"
            ))
        })
}

/// The quantisation of `style`, `step` and `guard_bits`, those `set` names,
/// the rest the default's, which is each preset's.
fn quantisation(
    set: (bool, bool, bool),
    style: u32,
    step: f64,
    guard_bits: u32,
) -> Result<Quantisation, Fail> {
    let mut q = Quantisation::new();
    if set.0 {
        q = q.style(match style {
            0 => QuantisationStyle::Expounded,
            1 => QuantisationStyle::Derived,
            s => {
                return Err(arg(format!(
                    "quantisation_style {s} is not a pnj2k_quantisation_style"
                )));
            }
        });
    }
    if set.1 {
        q = q.step(step);
    }
    if set.2 {
        q = q.guard_bits(narrow(guard_bits, "guard_bits")?);
    }
    Ok(q)
}

/// `v` as a narrower integer, or a failure naming `name`.
fn narrow<T: TryFrom<u32>>(v: u32, name: &str) -> Result<T, Fail> {
    T::try_from(v).map_err(|_| arg(format!("{name} is {v}, past its range")))
}

/// The precinct exponents `ptr` holds, `count` pairs of bytes.
///
/// # Safety
///
/// As `elements`.
unsafe fn precincts(ptr: *const u8, count: usize) -> Result<Vec<(u8, u8)>, Fail> {
    let n = count
        .checked_mul(2)
        .ok_or_else(|| arg("precinct_count is past any buffer"))?;
    // SAFETY: as this function's contract.
    let v = unsafe { elements(ptr, n, "precincts") }?;
    Ok(v.chunks(2).map(|p| (p[0], p[1])).collect())
}

/// `params` with the members of `c` its `fields` name set, and the markers
/// `extra` beside those it names.
///
/// # Safety
///
/// Every pointer in `c` that a field it names reads is NULL where its count
/// is 0, and otherwise points to that many readable values or structs, as
/// the struct's documentation says.
pub(crate) unsafe fn codestream(
    mut e: EncodeParamsBuilder,
    c: &pnj2k_codestream_params,
    extra: Markers,
) -> Result<EncodeParamsBuilder, Fail> {
    let known = (PNJ2K_CS_DROP_OPAQUE_ALPHA << 1) - 1;
    if c.fields & !known != 0 {
        return Err(arg(format!(
            "pnj2k_codestream_params.fields has unknown bits {:#x}",
            c.fields & !known
        )));
    }
    let has = |f: u64| c.fields & f != 0;
    if has(PNJ2K_CS_TILES) {
        match (c.tile_width, c.tile_height) {
            (0, 0) if (c.tile_x0, c.tile_y0) == (0, 0) => {}
            (0, 0) => return Err(arg("a tile grid origin for one tile")),
            (w, h) => e = e.tiles(Tiles::new(w, h).offset(c.tile_x0, c.tile_y0)),
        }
    }
    if has(PNJ2K_CS_TILE_PARTS) {
        e = e.tile_parts(match c.tile_parts {
            0 => TileParts::One,
            1 => TileParts::Resolutions,
            2 => TileParts::Layers,
            3 => TileParts::Components,
            t => return Err(arg(format!("tile_parts {t} is not a pnj2k_tile_parts"))),
        });
    }
    if has(PNJ2K_CS_TILE_ALLOCATION) {
        e = e.tile_allocation(match c.tile_allocation {
            0 => TileAllocation::Global,
            1 => TileAllocation::PerTile,
            t => {
                return Err(arg(format!(
                    "tile_allocation {t} is not a pnj2k_tile_allocation"
                )));
            }
        });
    }
    if has(PNJ2K_CS_LEVELS) {
        e = e.levels(narrow(c.levels, "levels")?);
    }
    if has(PNJ2K_CS_COLOUR_TRANSFORM) {
        e = e.colour_transform(Some(c.colour_transform != 0));
    }
    if has(PNJ2K_CS_CODE_BLOCKS) {
        e = e.code_blocks(c.block_width, c.block_height);
    }
    if has(PNJ2K_CS_BLOCK_STYLE) {
        e = e.block_style(block_style(c.block_style)?);
    }
    if has(PNJ2K_CS_HT_SETS) {
        e = e.ht_sets(match c.ht_sets {
            0 => HtSets::Single,
            1 => HtSets::Multiple,
            s => return Err(arg(format!("ht_sets {s} is not a pnj2k_ht_sets"))),
        });
    }
    if has(PNJ2K_CS_PRECINCTS) {
        // SAFETY: as this function's contract.
        e = e.precincts(&unsafe { precincts(c.precincts, c.precinct_count) }?);
    }
    if has(PNJ2K_CS_PROGRESSION) {
        e = e.progression(progression(c.progression)?);
    }
    if has(PNJ2K_CS_PROGRESSION_CHANGES) {
        // SAFETY: as this function's contract.
        let changes = unsafe { read_array(c.progression_changes, c.progression_change_count) }?;
        let changes = changes
            .iter()
            .map(|p| {
                Ok(ProgressionChange::new(
                    progression(p.progression)?,
                    narrow(p.resolution_start, "resolution_start")?
                        ..narrow(p.resolution_end, "resolution_end")?,
                    narrow(p.component_start, "component_start")?
                        ..narrow(p.component_end, "component_end")?,
                    narrow(p.layer_end, "layer_end")?,
                ))
            })
            .collect::<Result<Vec<_>, Fail>>()?;
        e = e.progression_changes(&changes);
    }
    if has(PNJ2K_CS_LAYERS) {
        // SAFETY: as this function's contract.
        let layers = unsafe { read_array(c.layers, c.layer_count) }?;
        let layers = layers
            .iter()
            .map(|l| {
                Ok(match l.kind {
                    0 => Layer::All,
                    1 if l.value >= 0.0 && l.value < 2f64.powi(63) && l.value.fract() == 0.0 => {
                        Layer::Bytes(l.value as u64)
                    }
                    1 => {
                        return Err(arg(format!(
                            "a layer of {} bytes, not a whole number of them",
                            l.value
                        )));
                    }
                    2 => Layer::Slope(l.value),
                    3 => Layer::Psnr(l.value),
                    k => return Err(arg(format!("layer kind {k} is not a pnj2k_layer_kind"))),
                })
            })
            .collect::<Result<Vec<_>, Fail>>()?;
        e = e.layers(&layers);
    }
    let q = (
        has(PNJ2K_CS_QUANTISATION_STYLE),
        has(PNJ2K_CS_STEP),
        has(PNJ2K_CS_GUARD_BITS),
    );
    if q != (false, false, false) {
        e = e.quantisation(quantisation(q, c.quantisation_style, c.step, c.guard_bits)?);
    }
    let mut markers = extra;
    if has(PNJ2K_CS_MARKERS) {
        let all = [
            (PNJ2K_MARKER_SOP, Markers::SOP),
            (PNJ2K_MARKER_EPH, Markers::EPH),
            (PNJ2K_MARKER_TLM, Markers::TLM),
            (PNJ2K_MARKER_PLT, Markers::PLT),
            (PNJ2K_MARKER_PLM, Markers::PLM),
            (PNJ2K_MARKER_PPM, Markers::PPM),
            (PNJ2K_MARKER_PPT, Markers::PPT),
        ];
        let unknown = all.iter().fold(c.markers, |m, &(bit, _)| m & !bit);
        if unknown != 0 {
            return Err(arg(format!(
                "markers {unknown:#x} has bits no PNJ2K_MARKER_* flag names"
            )));
        }
        for (bit, marker) in all {
            if c.markers & bit != 0 {
                markers |= marker;
            }
        }
    }
    e = e.markers(markers);
    if has(PNJ2K_CS_PROFILE) {
        e = e.profile(match c.profile {
            0 => Profile::Unrestricted,
            1 => Profile::Zero,
            2 => Profile::One,
            p => return Err(arg(format!("profile {p} is not a pnj2k_profile"))),
        });
    }
    if has(PNJ2K_CS_COMPONENTS) {
        // SAFETY: as this function's contract.
        for p in unsafe { read_array(c.components, c.component_count) }? {
            // SAFETY: as this function's contract.
            let params = unsafe { component(&p) }?;
            e = e.component(narrow(p.component, "component")?, params);
        }
    }
    if has(PNJ2K_CS_ROI) {
        // SAFETY: as this function's contract; a NULL `roi` is refused.
        let r = unsafe { read_in(c.roi) }?;
        // SAFETY: as this function's contract.
        e = e.roi(unsafe { roi(&r) }?);
    }
    if has(PNJ2K_CS_COMMENTS) {
        // SAFETY: as this function's contract.
        for com in unsafe { read_array(c.comments, c.comment_count) }? {
            // SAFETY: as this function's contract.
            let data = unsafe { bytes(com.data, com.len) }?;
            e = match com.registration {
                0 => e.binary_comment(data),
                1 => e.comment(
                    std::str::from_utf8(data).map_err(|_| arg("a text comment is not UTF-8"))?,
                ),
                r => return Err(arg(format!("comment registration {r}: 0 or 1"))),
            };
        }
    }
    if has(PNJ2K_CS_REGISTRATION) {
        let n = c
            .registration_count
            .checked_mul(2)
            .ok_or_else(|| arg("registration_count is past any buffer"))?;
        // SAFETY: as this function's contract.
        let v = unsafe { elements(c.registration, n, "registration") }?;
        let offsets: Vec<(u16, u16)> = v.chunks(2).map(|p| (p[0], p[1])).collect();
        e = e.registration(&offsets);
    }
    if has(PNJ2K_CS_WEIGHTING_STRENGTH) {
        e = e.weighting_strength(c.weighting_strength);
    }
    if has(PNJ2K_CS_ALPHA_WEIGHT) {
        e = e.alpha_weight(c.alpha_weight);
    }
    if has(PNJ2K_CS_DROP_OPAQUE_ALPHA) {
        e = e.drop_opaque_alpha(c.drop_opaque_alpha != 0);
    }
    Ok(e)
}

/// The component parameters `p` describes.
///
/// # Safety
///
/// `p.precincts` is NULL where `p.precinct_count` is 0, and otherwise
/// points to `2 * p.precinct_count` readable bytes.
unsafe fn component(p: &pnj2k_component_params) -> Result<ComponentParams, Fail> {
    let known = (PNJ2K_COMP_QUANTISATION << 1) - 1;
    if p.fields & !known != 0 {
        return Err(arg(format!(
            "pnj2k_component_params.fields has unknown bits {:#x}",
            p.fields & !known
        )));
    }
    let has = |f: u64| p.fields & f != 0;
    let mut c = ComponentParams::new();
    if has(PNJ2K_COMP_LEVELS) {
        c = c.levels(narrow(p.levels, "levels")?);
    }
    if has(PNJ2K_COMP_REVERSIBLE) {
        c = c.reversible(p.reversible != 0);
    }
    if has(PNJ2K_COMP_CODE_BLOCKS) {
        c = c.code_blocks(p.block_width, p.block_height);
    }
    if has(PNJ2K_COMP_BLOCK_STYLE) {
        c = c.block_style(block_style(p.block_style)?);
    }
    if has(PNJ2K_COMP_PRECINCTS) {
        // SAFETY: as this function's contract.
        c = c.precincts(&unsafe { precincts(p.precincts, p.precinct_count) }?);
    }
    if has(PNJ2K_COMP_QUANTISATION) {
        c = c.quantisation(quantisation(
            (true, true, true),
            p.quantisation_style,
            p.step,
            p.guard_bits,
        )?);
    }
    Ok(c)
}

/// The region of interest `r` describes.
///
/// # Safety
///
/// Each of `r`'s pointers is NULL or points to the values its
/// documentation says. A NULL one whose count or size is not 0 is refused.
unsafe fn roi(r: &pnj2k_roi) -> Result<Roi, Fail> {
    let mut roi = Roi::new();
    let n = r
        .rect_count
        .checked_mul(4)
        .ok_or_else(|| arg("rect_count is past any buffer"))?;
    // SAFETY: as this function's contract.
    for q in unsafe { elements(r.rects, n, "rects") }?.chunks(4) {
        roi = roi.rect(q[0], q[1], q[2], q[3]);
    }
    if !r.mask.is_null() || r.mask_width != 0 || r.mask_height != 0 {
        let n = (r.mask_width as usize)
            .checked_mul(r.mask_height as usize)
            .ok_or_else(|| arg("the mask is larger than any buffer"))?;
        // SAFETY: as this function's contract.
        let mask = unsafe { elements(r.mask, n, "mask") }?;
        roi = roi.mask(
            r.mask_width,
            r.mask_height,
            mask.iter().map(|&b| b != 0).collect(),
        );
    }
    if !r.components.is_null() || r.component_count != 0 {
        // SAFETY: as this function's contract.
        roi = roi.components(unsafe { elements(r.components, r.component_count, "components") }?);
    }
    Ok(roi)
}

/// The JP2 header `j` describes.
///
/// # Safety
///
/// Each of `j`'s pointers is NULL or points to the values or structs its
/// documentation says. A NULL one whose count is not 0 is refused.
pub(crate) unsafe fn jp2(j: &pnj2k_jp2_params) -> Result<Jp2, Fail> {
    if j.flags & !PNJ2K_JP2_COLOURSPACE_UNKNOWN != 0 {
        return Err(arg(format!(
            "pnj2k_jp2_params.flags has unknown bits {:#x}",
            j.flags & !PNJ2K_JP2_COLOURSPACE_UNKNOWN
        )));
    }
    let mut out = Jp2::new().colourspace_unknown(j.flags & PNJ2K_JP2_COLOURSPACE_UNKNOWN != 0);
    if !j.icc.is_null() || j.icc_len != 0 {
        // SAFETY: as this function's contract.
        let icc = unsafe { elements(j.icc, j.icc_len, "icc") }?;
        if j.enumerated != 0 {
            return Err(arg("both an enumerated colour space and an ICC profile"));
        }
        out = out.colour(Colour::Icc(icc.to_vec()));
    } else if j.enumerated != 0 {
        out = out.colour(Colour::Enumerated(j.enumerated));
    }
    // SAFETY: as this function's contract.
    let mapping = unsafe { read_array(j.mapping, j.mapping_count) }?;
    if !j.palette_columns.is_null() || j.palette_column_count != 0 {
        // SAFETY: as this function's contract.
        let columns: Vec<(u8, bool)> =
            unsafe { elements(j.palette_columns, j.palette_column_count, "palette_columns") }?
                .iter()
                .map(|&b| ((b & 0x7F) + 1, b & 0x80 != 0))
                .collect();
        // SAFETY: as this function's contract.
        let values =
            unsafe { elements(j.palette_values, j.palette_value_count, "palette_values") }?;
        let mapping = mapping
            .iter()
            .map(|m| {
                let component = narrow(m.component, "mapping component")?;
                Ok(match m.palette_column {
                    -1 => ComponentMapping::direct(component),
                    c @ 0..=255 => ComponentMapping::palette(component, c as u8),
                    c => return Err(arg(format!("palette_column {c}: -1, or 0 to 255"))),
                })
            })
            .collect::<Result<Vec<_>, Fail>>()?;
        out = out.palette(Palette::new(&columns, values.to_vec()), &mapping);
    } else if j.palette_value_count != 0 {
        return Err(arg("palette_values without palette_columns"));
    } else if !mapping.is_empty() {
        return Err(arg("a component mapping without a palette"));
    }
    // SAFETY: as this function's contract.
    let channels = unsafe { read_array(j.channels, j.channel_count) }?
        .iter()
        .map(|c| {
            Ok(ChannelDefinition::new(
                narrow(c.channel, "channel")?,
                narrow(c.kind, "channel kind")?,
                narrow(c.association, "channel association")?,
            ))
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    if !channels.is_empty() {
        out = out.channels(&channels);
    }
    let resolution = |r: &pnj2k_resolution| -> Result<Resolution, Fail> {
        let exponent = |e: i32, name: &str| {
            i8::try_from(e).map_err(|_| arg(format!("{name} is {e}, past -128 to 127")))
        };
        Ok(Resolution::new(
            (
                narrow(r.vertical_numerator, "vertical_numerator")?,
                narrow(r.vertical_denominator, "vertical_denominator")?,
                exponent(r.vertical_exponent, "vertical_exponent")?,
            ),
            (
                narrow(r.horizontal_numerator, "horizontal_numerator")?,
                narrow(r.horizontal_denominator, "horizontal_denominator")?,
                exponent(r.horizontal_exponent, "horizontal_exponent")?,
            ),
        ))
    };
    if !j.capture_resolution.is_null() {
        // SAFETY: as this function's contract.
        out = out.capture_resolution(resolution(&unsafe { read_in(j.capture_resolution) }?)?);
    }
    if !j.display_resolution.is_null() {
        // SAFETY: as this function's contract.
        out = out.display_resolution(resolution(&unsafe { read_in(j.display_resolution) }?)?);
    }
    Ok(out)
}
