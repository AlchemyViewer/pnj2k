//! Probing, and the codestream object: parsed once, decoded many times,
//! extended as bytes arrive.

use std::ptr;

use pnj2k::{Codestream, Info, Progression};

use crate::decoder::{
    Params, decode_image, decode_planes, image_info, parse_options, pnj2k_decoder, pnj2k_planes,
    reach_out, with_decoder,
};
use crate::ffi::{Fail, arg, bytes, catch, guard, write_out};
use crate::types::*;

/// A parsed codestream: its headers, and where its packet data lies.
///
/// It holds no reference to the data: each call is handed the data again,
/// the same bytes or a longer prefix of them, so that a buffer that grows
/// as bytes arrive can move between calls. Any number of threads may decode
/// from one codestream at once; extending it needs it alone.
#[derive(Debug)]
pub struct pnj2k_codestream {
    cs: Codestream,
}

/// An info as C sees it.
fn info_out(i: &Info, max_reduce: u8) -> pnj2k_info {
    use pnj2k_progression::*;
    let progression = match i.progression {
        Progression::Lrcp => PNJ2K_PROGRESSION_LRCP,
        Progression::Rlcp => PNJ2K_PROGRESSION_RLCP,
        Progression::Rpcl => PNJ2K_PROGRESSION_RPCL,
        Progression::Pcrl => PNJ2K_PROGRESSION_PCRL,
        Progression::Cprl => PNJ2K_PROGRESSION_CPRL,
        _ => unreachable!("a progression this API does not name"),
    };
    pnj2k_info {
        struct_size: size_of::<pnj2k_info>(),
        width: i.width,
        height: i.height,
        x_offset: i.x_offset,
        y_offset: i.y_offset,
        components: i.components.into(),
        precision: i.precision.into(),
        tile_width: i.tile_width,
        tile_height: i.tile_height,
        tiles: i.tiles,
        levels: i.levels.into(),
        max_reduce: max_reduce.into(),
        layers: i.layers.into(),
        progression: progression as u32,
        code_block_width: i.code_block_width,
        code_block_height: i.code_block_height,
        profile: i.profile.into(),
        is_signed: i.signed,
        subsampled: i.subsampled,
        reversible: i.reversible,
        colour_transform: i.colour_transform,
        jp2: i.jp2,
    }
}

/// Reads the size, components, levels and layers of a codestream or JP2
/// file from its main header, without allocating and without decoding.
/// Only the main header is read, up to its coding style (COD) marker
/// segment, so a prefix holding that much is enough.
///
/// # Safety
///
/// `data` points to `len` readable bytes, or is NULL with `len` 0; `info`
/// is NULL or points to a `pnj2k_info` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_probe(
    data: *const u8,
    len: usize,
    info: *mut pnj2k_info,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let data = unsafe { bytes(data, len) }?;
        let i = pnj2k::probe(data)?;
        // SAFETY: as this function's contract.
        unsafe { write_out(info, &info_out(&i, i.levels)) }
    })
}

/// The codestream behind `cs`.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse`, not yet
/// freed, that no thread is extending.
unsafe fn codestream<'a>(cs: *const pnj2k_codestream) -> Result<&'a Codestream, Fail> {
    // SAFETY: as this function's contract.
    unsafe { cs.as_ref() }
        .map(|c| &c.cs)
        .ok_or_else(|| arg("the codestream is NULL"))
}

/// Parses a raw codestream or a JP2 file: the main header, and where each
/// tile-part's packets lie. `params` may be NULL for lenient mode and the
/// default limits, which its decodes keep. `*out` is set to the codestream,
/// or NULL on failure; free it with `pnj2k_codestream_free`.
///
/// `dec` keeps the failure's message and the parse's warnings.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`
/// that no other thread is using; `data` points to `len` readable bytes, or
/// is NULL with `len` 0; `params` is NULL or points to a
/// `pnj2k_parse_params` whose `struct_size` is set; `out` is NULL or
/// points to a writable `pnj2k_codestream*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_parse(
    dec: *mut pnj2k_decoder,
    data: *const u8,
    len: usize,
    params: *const pnj2k_parse_params,
    out: *mut *mut pnj2k_codestream,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |d| {
            if out.is_null() {
                return Err(arg("the pnj2k_codestream* pointer is NULL"));
            }
            out.write(ptr::null_mut());
            let data = bytes(data, len)?;
            let (mode, limits) = parse_options(params)?;
            let cs = Codestream::parse_with_limits(data, mode, limits)?;
            d.record(cs.warnings(), None);
            out.write(Box::into_raw(Box::new(pnj2k_codestream { cs })));
            Ok(())
        })
    }
}

/// Frees a codestream. NULL is ignored.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` that no
/// thread is using, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_free(cs: *mut pnj2k_codestream) {
    if !cs.is_null() {
        // SAFETY: as this function's contract, `cs` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(cs) }));
    }
}

/// Takes a longer prefix of the same data: the headers it adds are parsed,
/// and every tile's packets are read, carrying on from where the last call
/// stopped. Decodes and reaches given exactly this data then use the
/// packets read here. On failure the codestream is still the one parsed
/// before, though its decodes may read its packets again.
///
/// Fails with `PNJ2K_DATA_MISMATCH` where `data` is shorter
/// than the data already parsed or its main header differs. The data must
/// be the same file: a different one with the same main header is not
/// detected.
///
/// # Safety
///
/// As `pnj2k_codestream_parse`, `cs` a codestream from it that no other
/// thread is using.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_extend(
    dec: *mut pnj2k_decoder,
    cs: *mut pnj2k_codestream,
    data: *const u8,
    len: usize,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |d| {
            let c = cs.as_mut().ok_or_else(|| arg("the codestream is NULL"))?;
            let data = bytes(data, len)?;
            c.cs.extend(data)?;
            d.record(c.cs.warnings(), None);
            Ok(())
        })
    }
}

/// Fills `out` with what the codestream's main header says, and in
/// `max_reduce` the most levels a decode of it can discard.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse`, not yet
/// freed, that no thread is extending; `out` is NULL or points to a
/// `pnj2k_info` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_info(
    cs: *const pnj2k_codestream,
    out: *mut pnj2k_info,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let cs = unsafe { codestream(cs) }?;
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &info_out(&cs.info(), cs.min_levels())) }
    })
}

/// Fills `out` with component `index` as the SIZ marker segment describes
/// it.
///
/// # Safety
///
/// As `pnj2k_codestream_info`, `out` NULL or pointing to a
/// `pnj2k_component` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_component(
    cs: *const pnj2k_codestream,
    index: usize,
    out: *mut pnj2k_component,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let cs = unsafe { codestream(cs) }?;
        let comps = cs.components();
        let c = comps.get(index).ok_or_else(|| {
            arg(format!(
                "component {index} of {} does not exist",
                comps.len()
            ))
        })?;
        let value = pnj2k_component {
            struct_size: size_of::<pnj2k_component>(),
            precision: c.precision.into(),
            dx: c.dx.into(),
            dy: c.dy.into(),
            is_signed: c.signed,
        };
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &value) }
    })
}

/// The number of comment (COM) marker segments; 0 for NULL.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse`, not yet
/// freed, that no thread is extending.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_comment_count(cs: *const pnj2k_codestream) -> usize {
    // SAFETY: as this function's contract.
    unsafe { codestream(cs) }.map_or(0, |cs| cs.comments().len())
}

/// Fills `out` with comment `index`, the main header's first.
///
/// # Safety
///
/// As `pnj2k_codestream_info`, `out` NULL or pointing to a
/// `pnj2k_comment` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_comment(
    cs: *const pnj2k_codestream,
    index: usize,
    out: *mut pnj2k_comment,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let cs = unsafe { codestream(cs) }?;
        let comments = cs.comments();
        let c = comments.get(index).ok_or_else(|| {
            arg(format!(
                "comment {index} of {} does not exist",
                comments.len()
            ))
        })?;
        let value = pnj2k_comment {
            struct_size: size_of::<pnj2k_comment>(),
            data: c.data.as_ptr(),
            len: c.data.len(),
            registration: c.registration.into(),
        };
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &value) }
    })
}

/// Fills `out` with how much of the codestream `data` holds, without
/// decoding: for each number of discarded levels, the quality layers whose
/// packets are wholly present. A decode of the same data reports the same.
///
/// # Safety
///
/// As `pnj2k_codestream_parse`, `cs` a codestream from it, not yet freed,
/// that no thread is extending, and `out` NULL or pointing to a
/// `pnj2k_reach` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_reach(
    dec: *mut pnj2k_decoder,
    cs: *const pnj2k_codestream,
    data: *const u8,
    len: usize,
    out: *mut pnj2k_reach,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |d| {
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let reach = cs.reach(data)?;
            write_out(out, &reach_out(&reach))?;
            d.record(&[], Some(reach));
            Ok(())
        })
    }
}

/// Fills `out`'s width, height, format, stride and size as a decode of
/// `params` would, without decoding: `size` is the bytes a buffer of
/// `stride` bytes a row needs, `stride` packed where it was 0. `out`'s
/// pixels are left alone.
///
/// # Safety
///
/// As `pnj2k_codestream_reach`, with `params` NULL or pointing to a
/// `pnj2k_decode_params` whose `struct_size` is set and whose pointers are
/// NULL or valid, and `out` NULL or pointing to a `pnj2k_image` whose
/// `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_image_info(
    dec: *mut pnj2k_decoder,
    cs: *const pnj2k_codestream,
    params: *const pnj2k_decode_params,
    out: *mut pnj2k_image,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |_| {
            let cs = codestream(cs)?;
            let params = Params::read(params)?;
            let req = params.request(cs.components().len())?;
            image_info(cs, &req, out)
        })
    }
}

/// Decodes the codestream from `data`, the data it was parsed from or a
/// longer prefix of it, into `out`, as `pnj2k_decode`
/// does. `params->parse` is ignored: the codestream's mode and limits hold.
///
/// # Safety
///
/// As `pnj2k_decode`, `cs` a codestream from
/// `pnj2k_codestream_parse`, not yet freed, that no thread is extending.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_decode(
    dec: *mut pnj2k_decoder,
    cs: *const pnj2k_codestream,
    data: *const u8,
    len: usize,
    params: *const pnj2k_decode_params,
    out: *mut pnj2k_image,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |d| {
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let req = params.request(cs.components().len())?;
            decode_image(d, cs, data, req, out)
        })
    }
}

/// Decodes the codestream from `data` into planes, as
/// `pnj2k_decode_planes` does.
/// `params->parse` is ignored.
///
/// # Safety
///
/// As `pnj2k_decode_planes`, `cs` a
/// codestream from `pnj2k_codestream_parse`, not yet freed, that no
/// thread is extending.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_decode_planes(
    dec: *mut pnj2k_decoder,
    cs: *const pnj2k_codestream,
    data: *const u8,
    len: usize,
    params: *const pnj2k_decode_params,
    out: *mut *mut pnj2k_planes,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with_decoder(dec, |d| {
            if !out.is_null() {
                out.write(ptr::null_mut());
            }
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let req = params.request(cs.components().len())?;
            decode_planes(d, cs, data, req, out)
        })
    }
}
