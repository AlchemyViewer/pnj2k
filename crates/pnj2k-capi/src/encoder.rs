//! Encoders: images to codestreams and JP2 files, from Part 1's defaults
//! or Second Life's upload profile.

use std::borrow::Cow;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

use pnj2k::{
    EncodeParams, Encoder, ImageRef,
    encode::{
        ComponentRef, ComponentSamples, Components, Content, Executor, ImageRef16, Markers,
        Weighting,
    },
};

use crate::decoder::{Spread, Threads, refuse_allocated};
use crate::ffi::{
    Allocator, Fail, Handle, Rows, Side, arg, bytes, catch, elements, overlap, read_array, read_in,
    read_known, with, write_known, write_out,
};
use crate::params;
use crate::types::{
    PNJ2K_ALIGNMENT, PNJ2K_ENCODE_FILL_TRANSPARENT, PNJ2K_ENCODE_FLIP_ROWS,
    PNJ2K_ENCODE_NO_QUALITY_CAP, PNJ2K_ENCODE_PACKET_LENGTHS, PNJ2K_ENCODE_REVERSIBLE,
    pnj2k_allocator, pnj2k_buffer, pnj2k_component_source, pnj2k_components, pnj2k_encode_params,
    pnj2k_image, pnj2k_pixel_format, pnj2k_sample_type, pnj2k_source, pnj2k_status,
};

/// An encoder: the working memory encodes reuse, and the last call's failure.
///
/// It also holds the allocator for the bytes it hands out.
///
/// A program makes one for each thread that encodes. It is used by one
/// thread at a time, and may be freed on any thread.
#[derive(Debug)]
pub struct pnj2k_encoder {
    encoder: Encoder,
    /// The threads of its own that its encodes spread over.
    threads: Threads,
    /// The codestream an encode writes before it is copied into memory
    /// from `alloc`, kept empty between calls for its capacity.
    bytes: Vec<u8>,
    alloc: Allocator,
    error: CString,
}

impl Handle for pnj2k_encoder {
    fn forget(&mut self) {
        self.error = CString::default();
    }

    fn reset(&mut self) {
        self.encoder = Encoder::new(EncodeParams::second_life());
        self.threads = Threads::default();
        self.bytes = Vec::new();
    }

    fn keep(&mut self, message: CString) {
        self.error = message;
    }
}

/// The `pnj2k_content` `v` names.
fn content(v: u32) -> Result<Content, Fail> {
    match v {
        0 => Ok(Content::Colour),
        1 => Ok(Content::Data),
        2 => Ok(Content::Normal),
        c => Err(arg(format!("content {c} is not a pnj2k_content"))),
    }
}

/// Makes an encoder.
///
/// `alloc`, which may be NULL for the system allocator, provides the
/// memory of the codestreams it hands to the caller. The encoder keeps a
/// copy of it, so `*alloc` itself need not outlive the call.
///
/// Returns NULL where `alloc` is malformed (a wrong `struct_size`, either
/// function NULL), or after an internal error, a panic caught at the
/// boundary. Free the encoder with `pnj2k_encoder_free`.
///
/// # Safety
///
/// `alloc` is NULL or points to a `pnj2k_allocator` whose functions follow
/// its contract for as long as the encoder and what it allocated live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_encoder_new(alloc: *const pnj2k_allocator) -> *mut pnj2k_encoder {
    catch(|| {
        // SAFETY: as this function's contract.
        let alloc = unsafe { Allocator::from_caller(alloc) }.ok()?;
        Some(Box::into_raw(Box::new(pnj2k_encoder {
            encoder: Encoder::new(EncodeParams::second_life()),
            threads: Threads::default(),
            bytes: Vec::new(),
            alloc,
            error: CString::default(),
        })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// Frees an encoder, and with it its message.
///
/// Codestreams it made stay valid. NULL is ignored.
///
/// # Safety
///
/// `enc` is NULL or an encoder from `pnj2k_encoder_new`, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_encoder_free(enc: *mut pnj2k_encoder) {
    if !enc.is_null() {
        // SAFETY: as this function's contract, `enc` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(enc) }));
    }
}

/// The message of the last call on `enc` that failed.
///
/// It is an empty string after a call that succeeded. It is valid until
/// the next encode or resize on `enc`, or its free. For NULL, the static
/// string "the encoder is NULL": the failure of a call given a NULL
/// encoder.
///
/// # Safety
///
/// `enc` is NULL or an encoder from `pnj2k_encoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_encoder_last_error(enc: *const pnj2k_encoder) -> *const c_char {
    // SAFETY: as this function's contract.
    match unsafe { enc.as_ref() } {
        Some(e) => e.error.as_ptr(),
        None => c"the encoder is NULL".as_ptr(),
    }
}

/// The largest `pnj2k_encode_params.rate`: a last lossy layer as large as
/// the raw image.
const MAX_RATE: f32 = 1.0;

/// The parameters `params` describes, or Part 1's defaults where it is
/// NULL, and the threads it asks the encode to spread over: the caller's
/// alone where it is NULL.
///
/// # Safety
///
/// As `read_in`; `params->comment` is NULL or a NUL-terminated string,
/// `params->codestream` and `params->jp2` are NULL or point to structs as
/// their documentation says, and `params->pool` is NULL or a pool that
/// lives for `'a`.
unsafe fn encode_params<'a>(
    params: *const pnj2k_encode_params,
) -> Result<(EncodeParams, Spread<'a>), Fail> {
    if params.is_null() {
        return Ok((EncodeParams::new(), Spread::new(0, None)));
    }
    // SAFETY: as this function's contract.
    let p = unsafe { read_in(params) }?;
    // SAFETY: as this function's contract.
    let over = Spread::new(p.threads, unsafe { p.pool.as_ref() });
    let mut e = match p.preset {
        0 => EncodeParams::builder(),
        1 => EncodeParams::second_life().into_builder(),
        v => return Err(arg(format!("preset {v} is not a pnj2k_preset"))),
    };
    let known = PNJ2K_ENCODE_REVERSIBLE
        | PNJ2K_ENCODE_FLIP_ROWS
        | PNJ2K_ENCODE_PACKET_LENGTHS
        | PNJ2K_ENCODE_FILL_TRANSPARENT
        | PNJ2K_ENCODE_NO_QUALITY_CAP;
    if p.flags & !known != 0 {
        return Err(arg(format!(
            "pnj2k_encode_params.flags has unknown bits {:#x}",
            p.flags & !known
        )));
    }
    let has = |f: u32| p.flags & f != 0;
    e = e
        .reversible(has(PNJ2K_ENCODE_REVERSIBLE))
        .flip_rows(has(PNJ2K_ENCODE_FLIP_ROWS))
        .fill_transparent(has(PNJ2K_ENCODE_FILL_TRANSPARENT))
        .content(content(p.content)?);
    e = match p.weighting {
        0 => e,
        1 => e.weighting(Weighting::Off),
        2 => e.weighting(Weighting::Chroma),
        3 if p.pixels_per_degree.is_finite() && p.pixels_per_degree > 0.0 => {
            e.weighting(Weighting::Distance(p.pixels_per_degree))
        }
        3 => {
            return Err(arg(
                "PNJ2K_WEIGHTING_DISTANCE needs pixels_per_degree above 0",
            ));
        }
        w => return Err(arg(format!("weighting {w} is not a pnj2k_weighting"))),
    };
    match (p.resize_width, p.resize_height) {
        (0, 0) => {}
        (0, _) | (_, 0) => return Err(arg("resize_width and resize_height are both 0 or neither")),
        (w, h) => e = e.resize(w, h),
    }
    if p.rate != 0.0 {
        if !(p.rate > 0.0 && p.rate <= MAX_RATE) {
            return Err(arg(format!(
                "rate is {}, not a fraction above 0 and at most {MAX_RATE}",
                p.rate
            )));
        }
        e = e.rate(f64::from(p.rate));
    }
    if has(PNJ2K_ENCODE_NO_QUALITY_CAP) {
        e = e.quality_cap(None);
    } else if p.quality_cap != 0.0 {
        if !(p.quality_cap.is_finite() && p.quality_cap > 0.0) {
            return Err(arg("quality_cap is not a positive mean squared error"));
        }
        e = e.quality_cap(Some(f64::from(p.quality_cap)));
    }
    if !p.comment.is_null() {
        // SAFETY: as this function's contract.
        let text = unsafe { CStr::from_ptr(p.comment) }
            .to_str()
            .map_err(|_| arg("pnj2k_encode_params.comment is not UTF-8"))?;
        e = e.comment(text);
    }
    // Added to the codestream's markers, where it has any.
    let markers = if has(PNJ2K_ENCODE_PACKET_LENGTHS) {
        Markers::PLT
    } else {
        Markers::NONE
    };
    if p.codestream.is_null() {
        e = e.markers(markers);
    } else {
        // SAFETY: as this function's contract.
        let c = unsafe { read_in(p.codestream) }?;
        // SAFETY: as this function's contract.
        e = unsafe { params::codestream(e, &c, markers) }?;
    }
    if !p.jp2.is_null() {
        // SAFETY: as this function's contract.
        let j = unsafe { read_in(p.jp2) }?;
        // SAFETY: as this function's contract.
        e = e.jp2(unsafe { params::jp2(&j) }?);
    }
    Ok((e.build()?, over))
}

/// Encodes `image` with `params` and writes the codestream to `out`.
///
/// NULL `params` selects the defaults. The encoder's allocator supplies
/// the buffer, which `pnj2k_buffer_free` releases. Sets `data`, `len`,
/// `capacity`, `release` and `release_user`. `enc` stores any error message.
///
/// The encode runs on the caller's thread, and on others beside it where
/// `params->threads` or `params->pool` asks: to the same bytes.
///
/// `out` is checked first. If both `data` and `release` are set, it still
/// holds library-owned bytes and the call returns `PNJ2K_INVALID_ARGUMENT`.
/// Free the buffer with `pnj2k_buffer_free` before encoding again.
/// Failure leaves `out` unchanged.
///
/// # Safety
///
/// `enc` is NULL or an encoder from `pnj2k_encoder_new` that no other
/// thread is using; `image` is NULL or points to a `pnj2k_source` whose
/// `struct_size` is set and whose `pixels` are `size` readable bytes;
/// `params` is NULL or points to a `pnj2k_encode_params` whose
/// `struct_size` is set, whose `comment` is NULL or NUL-terminated and whose
/// `pool` is NULL or a pool from `pnj2k_pool_new`; `out` is NULL or points
/// to a `pnj2k_buffer` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_encode(
    enc: *mut pnj2k_encoder,
    image: *const pnj2k_source,
    params: *const pnj2k_encode_params,
    out: *mut pnj2k_buffer,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(enc, |e| {
            // `out` first, so that an encode whose bytes have nowhere to go
            // does no work.
            let held = read_in(out)?;
            if held.release.is_some() && !held.data.is_null() {
                return Err(arg(
                    "out holds the bytes of an earlier encode: free them with pnj2k_buffer_free \
                     first",
                ));
            }
            let src = read_in(image)?;
            let (params, over) = encode_params(params)?;
            let pixels = bytes(src.pixels, src.size)?;
            if matches!(src.bits, 0 | 8) {
                let img = image_ref(&src, pixels)?;
                return encode_with(e, params, over, out, |enc, on, bytes| match on {
                    Some(on) => enc.on(on).encode_into(&img, bytes),
                    None => enc.encode_into(&img, bytes),
                });
            }
            // Rows of `uint16_t`, one component of `bits` a channel.
            let (samples, stride, channels) = deep_rows(&src, pixels)?;
            let img = ImageRef16::new(&samples, src.width, src.height, stride, channels)
                .precision(src.bits as u8);
            encode_with(e, params, over, out, |enc, on, bytes| match on {
                Some(on) => enc.on(on).encode_into(&img, bytes),
                None => enc.encode_into(&img, bytes),
            })
        })
    }
}

/// The samples of `src`'s rows of `uint16_t`, `pixels` its bytes, with the
/// samples from one row to the next and the channels.
///
/// They are the caller's own where its buffer is aligned for them and its
/// rows lie a whole number of samples apart, and otherwise a copy of the
/// rows packed together.
fn deep_rows<'a>(
    src: &pnj2k_source,
    pixels: &'a [u8],
) -> Result<(Cow<'a, [u16]>, usize, u8), Fail> {
    if !(9..=16).contains(&src.bits) {
        return Err(arg(format!(
            "pnj2k_source.bits is {}: 0 or 8 for bytes, 9 to 16 for uint16_t",
            src.bits
        )));
    }
    let Ok(channels @ 1..=16) = u8::try_from(src.channels) else {
        return Err(Fail::Request(format!(
            "an image of {} channels; 1 to 16 are taken",
            src.channels
        )));
    };
    let rows = Rows::new(
        src.width,
        2 * usize::from(channels),
        src.height,
        src.stride,
        Side::Source,
    )?;
    if pixels.len() < rows.needed {
        return Err(Fail::Request(format!(
            "a source buffer of {} bytes for an image of {}",
            pixels.len(),
            rows.needed
        )));
    }
    let pixels = &pixels[..rows.needed];
    // SAFETY: every pair of bytes is a `u16`, and `align_to` gives as
    // samples only the bytes that are aligned for one.
    let (before, samples, _) = unsafe { pixels.align_to::<u16>() };
    if before.is_empty() && samples.len() * 2 == pixels.len() && rows.stride.is_multiple_of(2) {
        return Ok((Cow::Borrowed(samples), rows.stride / 2, channels));
    }
    // A byte buffer need not be aligned for `uint16_t`, nor its rows an
    // even number of bytes apart: pairs of bytes in the machine's order are
    // the caller's samples all the same.
    let row = rows.row / 2;
    let mut packed = Vec::new();
    packed
        .try_reserve_exact(row * src.height as usize)
        .map_err(|_| Fail::Codec(pnj2k::Error::OutOfMemory))?;
    for y in 0..src.height as usize {
        let bytes = &pixels[y * rows.stride..y * rows.stride + rows.row];
        packed.extend(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&v| u16::from_ne_bytes(v)),
        );
    }
    Ok((Cow::Owned(packed), row, channels))
}

/// Encodes planar `image` with `params` and returns the codestream in `out`.
///
/// The allocation rules are those of `pnj2k_encode`. NULL `params` selects
/// the defaults. Components use their own `sample_type`, dimensions,
/// precision and subsampling.
///
/// Planar input cannot be resized or filled under alpha. Those requests
/// return `PNJ2K_INVALID_REQUEST`. Planar input always keeps opaque alpha
/// channels, including with the Second Life preset.
///
/// # Safety
///
/// `enc` is NULL or an encoder from `pnj2k_encoder_new` that no other
/// thread is using; `image` is NULL or points to a `pnj2k_components` whose
/// `struct_size` is set, its `components` `count` structs of the first's
/// `struct_size` each pointing to `size` readable bytes aligned for its
/// samples; `params` and `out` as `pnj2k_encode` has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_encode_components(
    enc: *mut pnj2k_encoder,
    image: *const pnj2k_components,
    params: *const pnj2k_encode_params,
    out: *mut pnj2k_buffer,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(enc, |e| {
            let held = read_in(out)?;
            if held.release.is_some() && !held.data.is_null() {
                return Err(arg(
                    "out holds the bytes of an earlier encode: free them with pnj2k_buffer_free \
                     first",
                ));
            }
            let img = read_in(image)?;
            let (params, over) = encode_params(params)?;
            let sources = read_array(img.components, img.count)?;
            if sources.is_empty() {
                return Err(arg("pnj2k_components holds no component"));
            }
            let refs = sources
                .iter()
                .map(|c| component_ref(c))
                .collect::<Result<Vec<_>, Fail>>()?;
            let image = Components::new(img.width, img.height, &refs).offset(img.x0, img.y0);
            encode_with(e, params, over, out, |enc, on, bytes| match on {
                Some(on) => enc.on(on).encode_into(&image, bytes),
                None => enc.encode_into(&image, bytes),
            })
        })
    }
}

/// The component `c` describes.
///
/// # Safety
///
/// `c.samples` points to `c.size` readable bytes aligned for its samples.
unsafe fn component_ref<'a>(c: &pnj2k_component_source) -> Result<ComponentRef<'a>, Fail> {
    const U8: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_U8 as u32;
    const U16: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_U16 as u32;
    const I32: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_I32 as u32;
    const I64: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_I64 as u32;
    const F32: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_F32 as u32;
    const F64: u32 = pnj2k_sample_type::PNJ2K_SAMPLES_F64 as u32;
    let floating = |name: &str| {
        Err(arg(format!(
            "sample_type is {name}: an encoder takes integer samples, not floating-point ones"
        )))
    };
    let unit = match c.sample_type {
        U8 => 1,
        U16 => 2,
        I32 => 4,
        I64 => 8,
        F32 => return floating("PNJ2K_SAMPLES_F32"),
        F64 => return floating("PNJ2K_SAMPLES_F64"),
        t => return Err(arg(format!("sample_type {t} is not a pnj2k_sample_type"))),
    };
    if !c.stride.is_multiple_of(unit) {
        return Err(arg(format!(
            "a stride of {} bytes, not a whole number of {unit}-byte samples",
            c.stride
        )));
    }
    let n = c.size / unit;
    // SAFETY: as this function's contract.
    let samples = unsafe {
        match c.sample_type {
            U8 => ComponentSamples::U8(elements(c.samples.cast::<u8>(), n, "samples")?),
            U16 => ComponentSamples::U16(elements(c.samples.cast::<u16>(), n, "samples")?),
            I32 => ComponentSamples::I32(elements(c.samples.cast::<i32>(), n, "samples")?),
            _ => ComponentSamples::I64(elements(c.samples.cast::<i64>(), n, "samples")?),
        }
    };
    // C sizes and strides are in bytes. ComponentRef strides count samples.
    let stride = if c.stride == 0 {
        c.width as usize
    } else {
        c.stride / unit
    };
    let separation = |v: u32, name: &str| match v {
        0 => Ok(1),
        1..=255 => Ok(v as u8),
        _ => Err(arg(format!("{name} is {v}: 1 to 255, or 0 for 1"))),
    };
    let precision = u8::try_from(c.precision)
        .map_err(|_| arg(format!("precision is {}: 1 to 38", c.precision)))?;
    Ok(ComponentRef::new(samples, c.width, c.height, stride)
        .precision(precision, c.is_signed != 0)
        .subsampling(separation(c.dx, "dx")?, separation(c.dy, "dy")?))
}

/// The image a `pnj2k_source` describes, its pixels `pixels`: 1 to 16
/// channels, in rows the buffer holds.
fn image_ref<'a>(src: &pnj2k_source, pixels: &'a [u8]) -> Result<ImageRef<'a>, Fail> {
    let Ok(channels @ 1..=16) = u8::try_from(src.channels) else {
        return Err(Fail::Request(format!(
            "an image of {} channels; 1 to 16 are taken",
            src.channels
        )));
    };
    let rows = Rows::new(
        src.width,
        channels.into(),
        src.height,
        src.stride,
        Side::Source,
    )?;
    if pixels.len() < rows.needed {
        return Err(Fail::Request(format!(
            "a source buffer of {} bytes for an image of {}",
            pixels.len(),
            rows.needed
        )));
    }
    Ok(ImageRef::new(
        pixels,
        src.width,
        src.height,
        rows.stride,
        channels,
    ))
}

/// Encodes with `params` what `encode` gives the encoder, into the
/// encoder's own buffer, then into memory from its allocator, described in
/// `out`. `encode` is handed the executor of the threads `over` asks for,
/// where those are more than the caller's.
///
/// # Safety
///
/// `out` is NULL or points to a `pnj2k_buffer` whose `struct_size` is set.
unsafe fn encode_with(
    e: &mut pnj2k_encoder,
    params: EncodeParams,
    over: Spread<'_>,
    out: *mut pnj2k_buffer,
    encode: impl FnOnce(&mut Encoder, Option<&dyn Executor>, &mut Vec<u8>) -> Result<(), pnj2k::Error>,
) -> Result<(), Fail> {
    e.encoder.set_params(params);
    let mut share = None;
    let executor = e.threads.executor(over, &mut share);
    let encoded = encode(&mut e.encoder, executor, &mut e.bytes);
    // SAFETY: as this function's contract.
    let handed = encoded
        .map_err(Fail::from)
        .and_then(|()| unsafe { hand_out(&e.alloc, &e.bytes, out) });
    e.bytes.clear();
    handed
}

/// Copies `bytes` into memory from `alloc` and describes it in `out`.
///
/// # Safety
///
/// `out` is NULL or points to a `pnj2k_buffer` whose `struct_size` is set.
pub(crate) unsafe fn hand_out(
    alloc: &Allocator,
    bytes: &[u8],
    out: *mut pnj2k_buffer,
) -> Result<(), Fail> {
    let capacity = bytes.len().max(1);
    let data = alloc.alloc(capacity)?;
    // SAFETY: `data` holds at least `bytes.len()` writable bytes, from the
    // allocator, and does not overlap `bytes`.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
    let (release, release_user) = alloc.release();
    let buf = pnj2k_buffer {
        struct_size: size_of::<pnj2k_buffer>(),
        data,
        len: bytes.len(),
        capacity,
        release,
        release_user,
    };
    // SAFETY: as this function's contract.
    if let Err(fail) = unsafe { write_out(out, &buf) } {
        // SAFETY: `data` came from this allocator for `capacity` bytes and
        // nothing else holds it.
        unsafe { alloc.free(data, capacity) };
        return Err(fail);
    }
    Ok(())
}

/// Resizes the image `image` describes to `width` by `height`.
///
/// The result goes into the caller's buffer in `out` (`pixels`, `size`
/// and, unless rows are packed, `stride`). The resize is the one an encode
/// asked to resize does: colour averaged in linear light, normal maps'
/// vectors renormalised, data averaged as it is, by `content`, a
/// `pnj2k_content`. Sets `out`'s width, height and stride, and its format
/// for one to four channels (0 for more). `enc` keeps the failure's
/// message.
///
/// `out`'s rows are checked before the resize: `out->stride` must hold a
/// row of `width` pixels of the source's channels (`PNJ2K_BUFFER_TOO_SMALL`
/// otherwise), its rows must not run past any buffer
/// (`PNJ2K_INVALID_ARGUMENT`), and `out->size` must hold them
/// (`PNJ2K_BUFFER_TOO_SMALL`). An image holding pixels a decode allocated,
/// or none, and a buffer overlapping the source are
/// `PNJ2K_INVALID_ARGUMENT`. A source or size the encoder cannot take is
/// `PNJ2K_INVALID_REQUEST`. On failure `out` is unchanged.
///
/// # Safety
///
/// `enc` is NULL or an encoder from `pnj2k_encoder_new` that no other
/// thread is using; `image` is NULL or points to a `pnj2k_source` whose
/// `struct_size` is set and whose `pixels` are `size` readable bytes; `out`
/// is NULL or points to a `pnj2k_image` whose `struct_size` is set and whose
/// `pixels` are `size` writable bytes that nothing else uses during the call.
#[unsafe(no_mangle)]
#[expect(
    clippy::missing_panics_doc,
    reason = "the entry point catches a panic and returns PNJ2K_INTERNAL"
)]
pub unsafe extern "C" fn pnj2k_resize(
    enc: *mut pnj2k_encoder,
    image: *const pnj2k_source,
    width: u32,
    height: u32,
    content: u32,
    out: *mut pnj2k_image,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(enc, |_| {
            let src = read_in(image)?;
            if !matches!(src.bits, 0 | 8) {
                return Err(Fail::Request(format!(
                    "a resize of {}-bit samples: 8-bit rows only",
                    src.bits
                )));
            }
            let pixels = bytes(src.pixels, src.size)?;
            let img = image_ref(&src, pixels)?;
            let content = self::content(content)?;
            let mut dst = read_in(out)?;
            refuse_allocated(&dst)?;
            if dst.pixels.is_null() {
                return Err(arg("the output pixels are NULL"));
            }
            let rows = Rows::new(
                width,
                src.channels as usize,
                height,
                dst.stride,
                Side::Output,
            )?;
            if dst.size < rows.needed {
                return Err(Fail::TooSmall(format!(
                    "the buffer is {} bytes; the image needs {}",
                    dst.size, rows.needed
                )));
            }
            if overlap(dst.pixels, rows.needed, src.pixels, src.size) {
                return Err(arg("the output overlaps the source"));
            }
            let resized = pnj2k::encode::resize(&img, width, height, content)?;
            // Packed rows of the size asked for, which `rows.needed` bounds.
            assert_eq!(
                resized.len(),
                rows.row * height as usize,
                "a resize gave other than packed rows of the size asked for"
            );
            for y in 0..height as usize {
                // SAFETY: `dst.pixels` holds `rows.needed` writable bytes,
                // checked above, which row `y` lies inside, `y * stride`
                // being at most `rows.needed - rows.row`; `resized` holds
                // packed rows of `rows.row` bytes; the two do not overlap.
                ptr::copy_nonoverlapping(
                    resized.as_ptr().add(y * rows.row),
                    dst.pixels.add(y * rows.stride),
                    rows.row,
                );
            }
            dst.width = width;
            dst.height = height;
            dst.stride = rows.stride;
            dst.format = match src.channels {
                1 => pnj2k_pixel_format::PNJ2K_FORMAT_GRAY8 as u32,
                2 => pnj2k_pixel_format::PNJ2K_FORMAT_GRAY_ALPHA8 as u32,
                3 => pnj2k_pixel_format::PNJ2K_FORMAT_RGB8 as u32,
                4 => pnj2k_pixel_format::PNJ2K_FORMAT_RGBA8 as u32,
                _ => 0,
            };
            write_out(out, &dst)
        })
    }
}

/// Frees the bytes an encode or a transcode gave.
///
/// The bytes, `capacity` of them, are freed through the function in
/// `buffer->release`, and `data`, `len`, `capacity`, `release` and
/// `release_user` are cleared. It needs no encoder or transcoder, runs on
/// any thread, and ignores NULL and a buffer whose `struct_size` it does
/// not take.
/// Fields a later header's struct holds past this library's are neither
/// read nor written.
///
/// # Safety
///
/// `buffer` is NULL or points to a `pnj2k_buffer` an encode or a transcode
/// filled in, its bytes not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_buffer_free(buffer: *mut pnj2k_buffer) {
    let _ = catch(|| {
        // SAFETY: as this function's contract.
        let Ok(mut buf) = (unsafe { read_known(buffer) }) else {
            return;
        };
        // An encode or a transcode gives at least a byte, so a capacity of
        // 0 is no allocation of this library's: nothing is released for it, as
        // `pnj2k_image_free` releases nothing.
        if let Some(release) = buf.release
            && !buf.data.is_null()
            && buf.capacity != 0
        {
            // SAFETY: an encode or a transcode set `release` to the
            // allocator that gave `data` for `capacity` bytes at
            // `PNJ2K_ALIGNMENT`.
            unsafe {
                release(
                    buf.release_user,
                    buf.data.cast(),
                    buf.capacity,
                    PNJ2K_ALIGNMENT,
                );
            };
        }
        buf.data = ptr::null_mut();
        buf.len = 0;
        buf.capacity = 0;
        buf.release = None;
        buf.release_user = ptr::null_mut();
        // SAFETY: as this function's contract; `read_known` read the same
        // struct.
        let _ = unsafe { write_known(buffer, &buf) };
    });
}
