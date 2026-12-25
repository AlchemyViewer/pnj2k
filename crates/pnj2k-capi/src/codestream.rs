//! Probing, and the codestream object: parsed once, decoded many times,
//! extended as bytes arrive.

use std::ptr;

use pnj2k::{Codestream, Info, Progression};

use crate::decoder::{
    Params, decode_image, decode_planes, image_info, parse_options, pnj2k_decoder, pnj2k_planes,
    reach_out,
};
use crate::ffi::{Fail, arg, bytes, catch, clear_out, guard, with, write_out};
use crate::types::{
    pnj2k_comment, pnj2k_component, pnj2k_decode_params, pnj2k_image, pnj2k_info,
    pnj2k_parse_params, pnj2k_progression, pnj2k_reach, pnj2k_status,
};

/// A parsed codestream: its headers, and where its packet data lies.
///
/// It holds no reference to the data: each call is handed the data again,
/// the same bytes or a longer prefix of them, so that a buffer that grows
/// as bytes arrive can move between calls. Any number of threads may
/// decode from, transcode, ask the reach of, or query one codestream at
/// once; extending it, parsing it again or freeing it needs it alone. It
/// outlives the decoder that parsed it, and may be freed on any thread.
#[derive(Debug)]
pub struct pnj2k_codestream {
    cs: Codestream,
}

// What `pnj2k_codestream::of` rests on: the handle is its codestream and
// nothing beside it. `repr(transparent)` would promise as much, but cbindgen
// takes such a struct for another name of its field's type, and writes that
// type's name in the header.
const _: () = assert!(
    size_of::<pnj2k_codestream>() == size_of::<Codestream>()
        && align_of::<pnj2k_codestream>() == align_of::<Codestream>()
        && std::mem::offset_of!(pnj2k_codestream, cs) == 0
);

impl pnj2k_codestream {
    /// `cs` as a handle, where it lies: a stream's, which stays the
    /// stream's. Only to be read through, and for as long as `cs` could be.
    pub(crate) fn of(cs: &Codestream) -> *const Self {
        ptr::from_ref(cs).cast()
    }
}

/// An info as C sees it.
fn info_out(i: &Info, max_reduce: u8) -> pnj2k_info {
    use pnj2k_progression::{
        PNJ2K_PROGRESSION_CPRL, PNJ2K_PROGRESSION_LRCP, PNJ2K_PROGRESSION_PCRL,
        PNJ2K_PROGRESSION_RLCP, PNJ2K_PROGRESSION_RPCL,
    };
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
        ht: i.ht(),
        reserved: [0; 2],
    }
}

/// Reads a codestream's or JP2 file's size, components, levels and layers.
///
/// Nothing is allocated or decoded. Only the main header is read, up to
/// its coding style (COD) marker segment, so a prefix holding that much is
/// enough. Takes no decoder, and so keeps no message:
/// `pnj2k_status_message` describes the status.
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

/// Reads a main header as `pnj2k_probe` does, within `params`' limits.
///
/// An image larger than `params` allows is refused as
/// `pnj2k_codestream_parse` refuses it, so that a probe ahead of a parse
/// with raised limits takes what the parse takes. `params` may be NULL for
/// the default limits; its mode is checked as a parse checks it, and
/// changes nothing, a probe warning of nothing.
///
/// # Safety
///
/// As `pnj2k_probe`; `params` is NULL or points to a `pnj2k_parse_params`
/// whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_probe_with_limits(
    data: *const u8,
    len: usize,
    params: *const pnj2k_parse_params,
    info: *mut pnj2k_info,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let data = unsafe { bytes(data, len) }?;
        // SAFETY: as this function's contract.
        let (_, limits) = unsafe { parse_options(params) }?;
        let i = pnj2k::probe_with_limits(data, limits)?;
        // SAFETY: as this function's contract.
        unsafe { write_out(info, &info_out(&i, i.levels)) }
    })
}

/// The codestream behind `cs`.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header`, not yet freed, that no thread is
/// extending or parsing again.
pub(crate) unsafe fn codestream<'a>(cs: *const pnj2k_codestream) -> Result<&'a Codestream, Fail> {
    // SAFETY: as this function's contract.
    unsafe { cs.as_ref() }
        .map(|c| &c.cs)
        .ok_or_else(|| arg("the codestream is NULL"))
}

/// Parses a raw codestream or a JP2 file.
///
/// The parse reads the main header, and where each tile-part's packets
/// lie. `params` may be NULL for lenient mode and the default limits,
/// which its decodes keep. `*out` is set to the codestream, or to NULL on
/// every failure; free it with `pnj2k_codestream_free`.
///
/// `dec` keeps the failure's message and the parse's warnings.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new` that no other thread
/// is using; `data` points to `len` readable bytes, or is NULL with `len`
/// 0; `params` is NULL or points to a `pnj2k_parse_params` whose
/// `struct_size` is set; `out` is NULL or points to a writable
/// `pnj2k_codestream*`.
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
        clear_out(out);
        with(dec, |d| {
            if out.is_null() {
                return Err(arg("the pnj2k_codestream* pointer is NULL"));
            }
            let data = bytes(data, len)?;
            let (mode, limits) = parse_options(params)?;
            let cs = Codestream::parse(data, pnj2k::ParseOptions::new().mode(mode).limits(limits))?;
            d.record(cs.warnings(), None);
            out.write(Box::into_raw(Box::new(pnj2k_codestream { cs })));
            Ok(())
        })
    }
}

/// Parses the main header `data` begins with alone, as a codestream of no
/// tile-part, which decodes to mid-grey.
///
/// Its decodes give every tile missing, each sample at the middle of its
/// component's range, with the warning `PNJ2K_WARNING_TRUNCATED`. It is for the first bytes of a stream, which `pnj2k_codestream_parse`
/// refuses with `PNJ2K_TRUNCATED` until they hold the SOT marker that ends
/// the main header, since a longer prefix may hold more of its marker
/// segments: a viewer decodes it where it would decode the texture, at the
/// image's size and in its pixel format. The main header's marker segments
/// `data` holds whole are read, up to its first SOT or EOC marker; a
/// segment the data ends inside is not, nor anything from the first SOT
/// marker on. So its levels, registration and comments may not be those of
/// the whole codestream. `pnj2k_codestream_extend` with more of the data
/// parses it as `pnj2k_codestream_parse` does.
///
/// A codestream whose EOC marker follows its main header parses as
/// `pnj2k_codestream_parse` gives it. The data is `PNJ2K_TRUNCATED` only
/// where it ends before the main header's SIZ, COD and QCD marker segments
/// are whole. Strict mode, which fails on every warning, refuses the rest
/// as `PNJ2K_STRICT`. Otherwise as `pnj2k_codestream_parse`, whose
/// arguments it takes.
///
/// # Safety
///
/// As `pnj2k_codestream_parse`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_parse_main_header(
    dec: *mut pnj2k_decoder,
    data: *const u8,
    len: usize,
    params: *const pnj2k_parse_params,
    out: *mut *mut pnj2k_codestream,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        clear_out(out);
        with(dec, |d| {
            if out.is_null() {
                return Err(arg("the pnj2k_codestream* pointer is NULL"));
            }
            let data = bytes(data, len)?;
            let (mode, limits) = parse_options(params)?;
            let cs = Codestream::parse_main_header(
                data,
                pnj2k::ParseOptions::new().mode(mode).limits(limits),
            )?;
            d.record(cs.warnings(), None);
            out.write(Box::into_raw(Box::new(pnj2k_codestream { cs })));
            Ok(())
        })
    }
}

/// Frees a codestream, on any thread, once no other thread uses it. NULL
/// is ignored.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header` that no thread is using, not used
/// again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_free(cs: *mut pnj2k_codestream) {
    if !cs.is_null() {
        // SAFETY: as this function's contract, `cs` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(cs) }));
    }
}

/// Takes a longer prefix of the same data.
///
/// Every header is parsed again, and every tile's packets are read,
/// carrying on from where the last call stopped. Decodes and reaches given
/// exactly this data then use the packets read here. Comments read from
/// the codestream before the call are no longer valid after it. On
/// failure, a panic's included, the codestream keeps the headers it had
/// before, though its decodes may read its packets again.
///
/// `data` must be the data the codestream was parsed from, or a longer
/// prefix of it; data found to be otherwise gives `PNJ2K_DATA_MISMATCH`.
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
        with(dec, |d| {
            let c = cs.as_mut().ok_or_else(|| arg("the codestream is NULL"))?;
            let data = bytes(data, len)?;
            c.cs.extend(data)?;
            d.record(c.cs.warnings(), None);
            Ok(())
        })
    }
}

/// Parses `data` in place of the data `cs` holds, with its mode and limits.
///
/// The codestream becomes what `pnj2k_codestream_parse` gives with the mode
/// and limits `cs` was parsed with, reusing its storage. Where `data` is a
/// raw codestream (not JP2) that begins with the main header this function
/// parsed last, plus the four bytes after it, and that header fit in 4 KiB
/// and was read without warnings or PPM marker segments, the main header is
/// taken again and only what follows it is parsed. `pnj2k_codestream_parse`
/// and `pnj2k_codestream_parse_main_header` keep nothing for this, so the
/// first call after either parses the whole header.
/// `pnj2k_codestream_extend` in between leaves what was kept. A program that
/// decodes one texture after another keeps one codestream for them all.
///
/// Comments read from the codestream before the call are no longer valid
/// after it. On failure, `cs` is left as it was, and `dec` keeps the
/// failure's message.
///
/// # Safety
///
/// As `pnj2k_codestream_extend`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_parse_again(
    dec: *mut pnj2k_decoder,
    cs: *mut pnj2k_codestream,
    data: *const u8,
    len: usize,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(dec, |d| {
            let c = cs.as_mut().ok_or_else(|| arg("the codestream is NULL"))?;
            let data = bytes(data, len)?;
            c.cs.parse_again(data)?;
            d.record(c.cs.warnings(), None);
            Ok(())
        })
    }
}

/// Fills `out` with what the codestream's main header says.
///
/// Its `max_reduce` is the most levels a decode of the codestream can
/// discard. Keeps no message.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header`, not yet freed, that no thread is
/// extending or parsing again; `out` is NULL or points to a `pnj2k_info` whose
/// `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_info(
    cs: *const pnj2k_codestream,
    out: *mut pnj2k_info,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let cs = unsafe { codestream(cs) }?;
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &info_out(&cs.info(), cs.max_reduce())) }
    })
}

/// Fills `out` with component `index` as the SIZ marker segment describes
/// it. Keeps no message.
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
            reserved: [0; 3],
        };
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &value) }
    })
}

/// The number of comment (COM) marker segments; 0 for NULL.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header`, not yet freed, that no thread is
/// extending or parsing again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_comment_count(cs: *const pnj2k_codestream) -> usize {
    // SAFETY: as this function's contract.
    unsafe { codestream(cs) }.map_or(0, |cs| cs.comments().len())
}

/// Fills `out` with comment `index`.
///
/// Comments are numbered in the order they appear, the main header's
/// before the tile-parts'. The comment's bytes are valid until the
/// codestream is extended, parsed again or freed. Keeps no message.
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
            reserved: 0,
        };
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &value) }
    })
}

/// The most resolution levels a decode can discard and still give an image
/// of at least `width` by `height` pixels.
///
/// It is what to set `pnj2k_decode_params.reduce` to for a thumbnail of that
/// size: never more than `pnj2k_info.max_reduce`, and 0 where the image
/// itself is smaller. The sizes are those of the whole image, as a decode of
/// no region gives it. 0 for NULL, and after an internal error, a panic
/// caught at the boundary.
///
/// # Safety
///
/// `cs` is NULL or a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header`, not yet freed, that no thread is
/// extending or parsing again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_reduce_for(
    cs: *const pnj2k_codestream,
    width: u32,
    height: u32,
) -> u32 {
    catch(|| {
        // SAFETY: as this function's contract.
        unsafe { cs.as_ref() }.map_or(0, |c| c.cs.reduce_for(width, height).into())
    })
    .unwrap_or(0)
}

/// Fills `out` with how much of the codestream `data` holds.
///
/// Nothing is decoded. For each number of discarded levels, `out` gives
/// the quality layers whose packets are wholly present. A decode of the
/// same data reports the same. `dec` keeps the failure's message.
///
/// # Safety
///
/// As `pnj2k_codestream_parse`, `cs` a codestream from it, not yet freed,
/// that no thread is extending or parsing again, and `out` NULL or pointing
/// to a `pnj2k_reach` whose `struct_size` is set.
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
        with(dec, |d| {
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let reach = cs.reach(data)?;
            write_out(out, &reach_out(&reach))?;
            d.record(&[], Some(reach));
            Ok(())
        })
    }
}

/// Gives where each quality layer of the codestream ends in `data`.
///
/// `ends[k]` is the length of a prefix of `data` that holds layers 0 to `k`
/// whole at full resolution: what a program fetching the file in pieces
/// asks for next. Nothing is decoded. Of a whole, undamaged codestream it is
/// the shortest such prefix, but where the packet headers are packed (PPM,
/// PPT), of which a shorter one may hold the layers too.
///
/// Writes the first `capacity` of them to `ends`, and how many there are,
/// the complete layers `data` holds, to `count`, whether or not `ends`
/// holds them all. `ends` may be NULL where `capacity` is 0, to ask how
/// many. `dec` keeps the failure's message; on failure neither is written.
/// The message and the warnings `dec` kept before are no longer valid,
/// whether or not the call succeeds.
///
/// # Safety
///
/// As `pnj2k_codestream_reach`, with `ends` pointing to `capacity` writable
/// values, or NULL where that is 0, and `count` NULL or pointing to one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_codestream_layer_ends(
    dec: *mut pnj2k_decoder,
    cs: *const pnj2k_codestream,
    data: *const u8,
    len: usize,
    ends: *mut u64,
    capacity: usize,
    count: *mut usize,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(dec, |_| {
            if count.is_null() {
                return Err(arg("count is NULL"));
            }
            if ends.is_null() && capacity != 0 {
                return Err(arg(format!("ends is NULL but capacity is {capacity}")));
            }
            let found = codestream(cs)?.layer_ends(bytes(data, len)?)?;
            for (k, &end) in found.iter().take(capacity).enumerate() {
                ends.add(k).write(end);
            }
            count.write(found.len());
            Ok(())
        })
    }
}

/// Fills `out` with the shape a decode of `params` would give.
///
/// Nothing is decoded. The call sets `out`'s width, height, format, stride
/// and size: `size` is the bytes a buffer of `stride` bytes per row needs,
/// `stride` packed where it was 0. `out`'s pixels, capacity, release and
/// `release_user` are left alone, so an image holding pixels the decoder
/// allocated still frees them. `dec` keeps the failure's message.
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
        with(dec, |_| {
            let cs = codestream(cs)?;
            let params = Params::read(params)?;
            let req = params.request()?;
            image_info(cs, &req, out)
        })
    }
}

/// Decodes the codestream from `data` into `out`, as `pnj2k_decode` does.
///
/// `data` is the data the codestream was parsed from, or a longer prefix of
/// it. `params->parse` is ignored: the codestream's mode and limits hold.
///
/// # Safety
///
/// As `pnj2k_decode`, `cs` a codestream from `pnj2k_codestream_parse` or
/// `pnj2k_codestream_parse_main_header`, not yet freed, that no thread is
/// extending or parsing again.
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
        with(dec, |d| {
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let req = params.request()?;
            decode_image(d, cs, data, req, params.spread(), out)
        })
    }
}

/// Decodes the codestream from `data` into planes, as `pnj2k_decode_planes`
/// does.
///
/// `*out` is set to the planes, or to NULL on every failure. `params->parse`
/// is ignored.
///
/// # Safety
///
/// As `pnj2k_decode_planes`, `cs` a codestream from
/// `pnj2k_codestream_parse`, not yet freed, that no thread is extending or
/// parsing again.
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
        clear_out(out);
        with(dec, |d| {
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let req = params.request()?;
            decode_planes(d, cs, data, req, params.spread(), out)
        })
    }
}
