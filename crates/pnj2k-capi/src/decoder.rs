//! Decoders, cancellation tokens, decodes into images and planes, and what
//! the last call on a decoder reported.

use std::ffi::{CString, c_char};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{ptr, slice};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, Error, Limits, Mode, Warning,
    decode::{Executor, ImageMut, PixelFormat, Plane, Planes, Reach, Samples},
};

use crate::ffi::{
    Allocator, Fail, Handle, Rows, Side, Unowned, arg, bytes, catch, clear_out, guard, overlap,
    read_in, read_known, status_text, text, with, write_known, write_out,
};
#[cfg(feature = "parallel")]
use crate::pool::Kept;
use crate::pool::{JoinedThreads, Share, most, pnj2k_pool};
use crate::types::{
    PNJ2K_ALIGNMENT, PNJ2K_FLIP_ROWS, PNJ2K_FLOAT_PLANES, PNJ2K_FLOATING_POINT, PNJ2K_INTERPOLATE,
    PNJ2K_REACH_LEVELS, PNJ2K_SRGB, PNJ2K_UPSAMPLE, pnj2k_allocator, pnj2k_decode_params,
    pnj2k_image, pnj2k_parse_params, pnj2k_pixel_format, pnj2k_plane, pnj2k_reach,
    pnj2k_sample_type, pnj2k_status, pnj2k_warning, pnj2k_warning_kind,
};

/// A decoder: the working memory decodes reuse, and what its last call
/// reported.
///
/// It also holds the allocator for what it hands out, and, after a one-shot
/// `pnj2k_decode` or `pnj2k_decode_planes` of a small raw codestream, that
/// parsed codestream (including its comments and, from the second parse on,
/// up to 4 KiB of the input's first bytes for main-header comparison) until
/// another decode replaces it or the decoder is freed.
///
/// A program makes one for each thread that decodes. It is used by one
/// thread at a time, and may be freed on any thread.
#[derive(Debug)]
pub struct pnj2k_decoder {
    decoder: Decoder,
    /// The last one-shot decode's parsed codestream, kept so that
    /// `pnj2k_decode` and `pnj2k_decode_planes` reuse its storage and main
    /// header through `Codestream::parse_again` where mode and limits match.
    codestream: Option<Codestream>,
    #[cfg(test)]
    reuse_count: usize,
    threads: Threads,
    alloc: Allocator,
    /// The last call's failure, or empty.
    error: CString,
    /// What the last call worked around, each with its message.
    warnings: Vec<(Warning, CString)>,
    /// The last decode's or reach's reach.
    reach: Option<Reach>,
}

impl pnj2k_decoder {
    /// Keeps what a successful call reported.
    pub(crate) fn record(&mut self, warnings: &[Warning], reach: Option<Reach>) {
        self.warnings = described(warnings);
        self.reach = reach;
    }

    /// Parses `data` with `mode` and `limits`, reusing the kept codestream
    /// through [`Codestream::parse_again`] where `data` opens with a raw
    /// codestream signature (SOC + SIZ) and the kept codestream's mode and
    /// limits match.
    ///
    /// Checking the raw signature avoids overwriting and then dropping a
    /// warm raw codestream when an occasional JP2 file passes through the
    /// same decoder.
    fn parse_one_shot(
        &mut self,
        data: &[u8],
        mode: Mode,
        limits: Limits,
    ) -> Result<Codestream, Fail> {
        let is_raw = data.starts_with(&[0xFF, 0x4F, 0xFF, 0x51]);
        if is_raw
            && let Some(mut cs) = self
                .codestream
                .take_if(|cs| cs.mode() == mode && *cs.limits() == limits)
        {
            note_reuse(self);
            match cs.parse_again(data) {
                Ok(()) => return Ok(cs),
                Err(e) => {
                    self.codestream = Some(cs);
                    return Err(e.into());
                }
            }
        }
        Ok(Codestream::parse(
            data,
            pnj2k::ParseOptions::new().mode(mode).limits(limits),
        )?)
    }

    /// Keeps `cs` for the next one-shot decode where it is a small raw
    /// codestream, so an idle decoder does not retain a large multi-tile parse
    /// or JP2 metadata such as an ICC profile.
    fn keep_codestream(&mut self, cs: Codestream) {
        let info = cs.info();
        if !info.jp2
            && info.tiles <= 2
            && info.components <= 16
            && cs.comments().len() <= 2
            && cs.comments().iter().all(|c| c.data.len() <= 256)
        {
            self.codestream = Some(cs);
        }
    }

    #[cfg(test)]
    pub(crate) fn has_cached_codestream(&self) -> bool {
        self.codestream.is_some()
    }

    #[cfg(test)]
    pub(crate) fn reuse_count(&self) -> usize {
        self.reuse_count
    }
}

#[cfg(test)]
fn note_reuse(d: &mut pnj2k_decoder) {
    d.reuse_count += 1;
}

#[cfg(not(test))]
fn note_reuse(_d: &mut pnj2k_decoder) {}

#[cfg(test)]
fn reset_reuse(d: &mut pnj2k_decoder) {
    d.reuse_count = 0;
}

#[cfg(not(test))]
fn reset_reuse(_d: &mut pnj2k_decoder) {}

/// `warnings`, each with its message, as a decoder or a transcoder keeps
/// them for `pnj2k_warning`.
pub(crate) fn described(warnings: &[Warning]) -> Vec<(Warning, CString)> {
    warnings
        .iter()
        .map(|w| (w.clone(), text(w.to_string())))
        .collect()
}

/// The threads a decoder spreads its decodes over, or an encoder its
/// encodes.
#[derive(Debug, Default)]
pub(crate) struct Threads {
    /// A pool of the threads the last decode spread over asked for.
    #[cfg(feature = "parallel")]
    pool: Option<Kept>,
    scoped: Option<JoinedThreads>,
}

impl Threads {
    /// The executor of a decode spread as `over` asks: its share of the
    /// pool it names, kept in `share`, or the decoder's own threads. `None`
    /// where the decode runs on its caller's thread alone.
    pub(crate) fn executor<'s, 'p>(
        &'s mut self,
        over: Spread<'p>,
        share: &'s mut Option<Share<'p>>,
    ) -> Option<&'s dyn Executor> {
        match over.pool {
            Some(pool) => {
                *share = pool.share(over.threads);
                share.as_ref().map(|s| s as &dyn Executor)
            }
            None => self.own(over.threads),
        }
    }

    /// An executor of `n` threads, or `None` where `n` is 0 or 1. Without
    /// the `parallel` feature, or where a pool cannot be built, it starts
    /// its threads for each decode.
    fn own(&mut self, n: u32) -> Option<&dyn Executor> {
        if n <= 1 {
            return None;
        }
        // No more than the machine runs at once, so that a count from the
        // caller, taken before any limit is checked, never starts more; a
        // decode is the same on any number.
        let n = (n as usize).min(most());
        if n <= 1 {
            return None;
        }
        #[cfg(feature = "parallel")]
        {
            let kept = self.pool.as_ref().map(Kept::pool);
            if kept.map(rayon::ThreadPool::current_num_threads) != Some(n) {
                self.pool = Kept::new(rayon::ThreadPoolBuilder::new().num_threads(n));
            }
            if let Some(kept) = &self.pool {
                return Some(kept.pool());
            }
        }
        Some(self.scoped.insert(JoinedThreads::new(n)))
    }

    /// The pool of the threads kept, where there are any.
    #[cfg(all(test, feature = "parallel"))]
    pub(crate) fn kept(&self) -> Option<&rayon::ThreadPool> {
        self.pool.as_ref().map(Kept::pool)
    }
}

/// The threads a caller asks a decode or an encode to spread over.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spread<'a> {
    /// How many, the caller's among them; of a pool, 0 for all of its.
    threads: u32,
    /// The pool whose threads they are, rather than the decoder's own.
    pool: Option<&'a pnj2k_pool>,
}

impl<'a> Spread<'a> {
    /// `threads` threads, the caller's among them, of `pool` where one is
    /// given, 0 then for all of its.
    pub(crate) fn new(threads: u32, pool: Option<&'a pnj2k_pool>) -> Self {
        Self { threads, pool }
    }
}

impl Handle for pnj2k_decoder {
    fn forget(&mut self) {
        self.error = CString::default();
        self.warnings.clear();
        self.reach = None;
    }

    fn reset(&mut self) {
        self.decoder = Decoder::new();
        self.codestream = None;
        reset_reuse(self);
    }

    fn keep(&mut self, message: CString) {
        self.error = message;
    }
}

/// Makes a decoder.
///
/// `alloc`, which may be NULL for the system allocator, provides the
/// memory the decoder hands to the caller: the pixels of images it
/// allocates and the samples of planes. The decoder keeps a copy of it, so
/// `*alloc` itself need not outlive the call.
///
/// Returns NULL where `alloc` is malformed (a wrong `struct_size`, either
/// function NULL), or after an internal error, a panic caught at the
/// boundary. Free the decoder with `pnj2k_decoder_free`.
///
/// # Safety
///
/// `alloc` is NULL or points to a `pnj2k_allocator` whose functions follow
/// its contract for as long as the decoder and what it allocated live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_new(alloc: *const pnj2k_allocator) -> *mut pnj2k_decoder {
    catch(|| {
        // SAFETY: as this function's contract.
        let alloc = unsafe { Allocator::from_caller(alloc) }.ok()?;
        Some(Box::into_raw(Box::new(pnj2k_decoder {
            decoder: Decoder::new(),
            codestream: None,
            #[cfg(test)]
            reuse_count: 0,
            threads: Threads::default(),
            alloc,
            error: CString::default(),
            warnings: Vec::new(),
            reach: None,
        })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// Frees a decoder, and with it its message and warnings.
///
/// Images and planes it decoded, and codestreams it parsed, stay valid. NULL
/// is ignored. It waits for the threads the decoder kept to end, as
/// `pnj2k_pool_free` does for a pool's.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_free(dec: *mut pnj2k_decoder) {
    if !dec.is_null() {
        // SAFETY: as this function's contract, `dec` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(dec) }));
    }
}

/// The message of the last call on `dec` that failed.
///
/// It is an empty string after a call that succeeded. It is valid until
/// the next parse, extend, reach, layer ends, image info or decode on
/// `dec`, or its free. For NULL, the static string "the decoder is NULL":
/// the failure of a call given a NULL decoder.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_last_error(dec: *const pnj2k_decoder) -> *const c_char {
    // SAFETY: as this function's contract.
    match unsafe { dec.as_ref() } {
        Some(d) => d.error.as_ptr(),
        None => c"the decoder is NULL".as_ptr(),
    }
}

/// A static description of a `pnj2k_status`.
///
/// It is "unknown status" for a value this library does not name.
/// `pnj2k_decoder_last_error` and `pnj2k_encoder_last_error` give the details
/// of a failure.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_status_message(status: u32) -> *const c_char {
    status_text(status).as_ptr()
}

/// How many warnings the last successful parse, extend or decode on `dec`
/// reported.
///
/// They are what lenient mode worked around. 0 after any other call on `dec`,
/// and for NULL.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_warning_count(dec: *const pnj2k_decoder) -> usize {
    // SAFETY: as this function's contract.
    unsafe { dec.as_ref() }.map_or(0, |d| d.warnings.len())
}

/// Fills `out` with warning `index` of the last successful call on `dec`.
///
/// Its message is valid until the next parse, extend, reach, layer ends,
/// image info or decode on `dec`, or its free. Keeps no message of its own
/// failure.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`; `out` is NULL or
/// points to a `pnj2k_warning` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_warning(
    dec: *const pnj2k_decoder,
    index: usize,
    out: *mut pnj2k_warning,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let d = unsafe { dec.as_ref() }.ok_or_else(|| arg("the decoder is NULL"))?;
        // SAFETY: as this function's contract.
        unsafe { write_warning(&d.warnings, index, out) }
    })
}

/// Fills `out` with warning `index` of `warnings`, which `described` gave.
///
/// # Safety
///
/// `out` is NULL or points to a `pnj2k_warning` whose `struct_size` is set.
pub(crate) unsafe fn write_warning(
    warnings: &[(Warning, CString)],
    index: usize,
    out: *mut pnj2k_warning,
) -> Result<(), Fail> {
    let (w, message) = warnings.get(index).ok_or_else(|| {
        arg(format!(
            "warning {index} of {} does not exist",
            warnings.len()
        ))
    })?;
    let (kind, code, offset, tile) = warning_fields(w);
    let value = pnj2k_warning {
        struct_size: size_of::<pnj2k_warning>(),
        message: message.as_ptr(),
        offset,
        kind: kind as u32,
        code,
        tile,
        reserved: 0,
    };
    // SAFETY: as this function's contract.
    unsafe { write_out(out, &value) }
}

/// A warning's kind, marker code, offset and tile.
pub(crate) fn warning_fields(w: &Warning) -> (pnj2k_warning_kind, u32, u64, u32) {
    use pnj2k_warning_kind::{
        PNJ2K_WARNING_BAD_HT_CODE_BLOCK, PNJ2K_WARNING_BAD_PACKET_HEADER,
        PNJ2K_WARNING_BAD_SEGMENT_LENGTH, PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL,
        PNJ2K_WARNING_BAD_TERMINATION, PNJ2K_WARNING_BAD_TILE_INDEX,
        PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH, PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED,
        PNJ2K_WARNING_DUPLICATE_SEGMENT, PNJ2K_WARNING_HT_NOT_DECLARED,
        PNJ2K_WARNING_HT_RESTRICTION, PNJ2K_WARNING_INVALID_BOX, PNJ2K_WARNING_INVALID_SEGMENT,
        PNJ2K_WARNING_LENGTH_MISMATCH, PNJ2K_WARNING_LENGTH_PAST_END,
        PNJ2K_WARNING_MARKER_IN_CODE_BLOCK, PNJ2K_WARNING_MISPLACED_BOX,
        PNJ2K_WARNING_MISPLACED_MARKER, PNJ2K_WARNING_MISSING_BOX, PNJ2K_WARNING_MISSING_EPH,
        PNJ2K_WARNING_MISSING_TILE, PNJ2K_WARNING_NO_TILE_PARTS, PNJ2K_WARNING_OTHER,
        PNJ2K_WARNING_PACKED_HEADER_SPLIT, PNJ2K_WARNING_PROFILE_RESTRICTION,
        PNJ2K_WARNING_PROGRESSION_SAMPLING, PNJ2K_WARNING_SEGMENT_OVERRUN,
        PNJ2K_WARNING_TILE_PART_ORDER, PNJ2K_WARNING_TOO_MANY_PASSES,
        PNJ2K_WARNING_TOO_MANY_VOLUMES, PNJ2K_WARNING_TRAILING_DATA,
        PNJ2K_WARNING_TRAILING_PACKET_DATA, PNJ2K_WARNING_TRUNCATED, PNJ2K_WARNING_UNKNOWN_MARKER,
    };
    let at = |offset: &usize| *offset as u64;
    match w {
        Warning::Truncated => (PNJ2K_WARNING_TRUNCATED, 0, 0, 0),
        Warning::TrailingData { offset } => (PNJ2K_WARNING_TRAILING_DATA, 0, at(offset), 0),
        Warning::TrailingPacketData { offset } => {
            (PNJ2K_WARNING_TRAILING_PACKET_DATA, 0, at(offset), 0)
        }
        Warning::LengthPastEnd { offset } => (PNJ2K_WARNING_LENGTH_PAST_END, 0, at(offset), 0),
        Warning::LengthMismatch { offset } => (PNJ2K_WARNING_LENGTH_MISMATCH, 0, at(offset), 0),
        Warning::UnknownMarker { code, offset, .. } => {
            (PNJ2K_WARNING_UNKNOWN_MARKER, (*code).into(), at(offset), 0)
        }
        Warning::SegmentOverrun { code, offset } => {
            (PNJ2K_WARNING_SEGMENT_OVERRUN, (*code).into(), at(offset), 0)
        }
        Warning::BadSegmentLength { code, offset } => (
            PNJ2K_WARNING_BAD_SEGMENT_LENGTH,
            (*code).into(),
            at(offset),
            0,
        ),
        Warning::InvalidSegment { code, offset } => {
            (PNJ2K_WARNING_INVALID_SEGMENT, (*code).into(), at(offset), 0)
        }
        Warning::PackedHeaderSplit { code, offset } => (
            PNJ2K_WARNING_PACKED_HEADER_SPLIT,
            (*code).into(),
            at(offset),
            0,
        ),
        Warning::MisplacedMarker { code, offset } => (
            PNJ2K_WARNING_MISPLACED_MARKER,
            (*code).into(),
            at(offset),
            0,
        ),
        Warning::DuplicateSegment { code, offset } => (
            PNJ2K_WARNING_DUPLICATE_SEGMENT,
            (*code).into(),
            at(offset),
            0,
        ),
        Warning::NoTileParts => (PNJ2K_WARNING_NO_TILE_PARTS, 0, 0, 0),
        Warning::MissingTile { tile } => (PNJ2K_WARNING_MISSING_TILE, 0, 0, *tile),
        Warning::TilePartOrder { offset } => (PNJ2K_WARNING_TILE_PART_ORDER, 0, at(offset), 0),
        Warning::BadTileIndex { offset } => (PNJ2K_WARNING_BAD_TILE_INDEX, 0, at(offset), 0),
        Warning::BadPacketHeader { tile } => (PNJ2K_WARNING_BAD_PACKET_HEADER, 0, 0, *tile),
        Warning::MissingEph { tile } => (PNJ2K_WARNING_MISSING_EPH, 0, 0, *tile),
        Warning::MarkerInCodeBlock { tile } => (PNJ2K_WARNING_MARKER_IN_CODE_BLOCK, 0, 0, *tile),
        Warning::TooManyPasses { tile } => (PNJ2K_WARNING_TOO_MANY_PASSES, 0, 0, *tile),
        Warning::BackgroundPastMb { tile } => (
            pnj2k_warning_kind::PNJ2K_WARNING_BACKGROUND_PAST_MB,
            0,
            0,
            *tile,
        ),
        Warning::BadSegmentationSymbol { tile } => {
            (PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL, 0, 0, *tile)
        }
        Warning::BadTermination { tile } => (PNJ2K_WARNING_BAD_TERMINATION, 0, 0, *tile),
        Warning::BadHtCodeBlock { tile } => (PNJ2K_WARNING_BAD_HT_CODE_BLOCK, 0, 0, *tile),
        Warning::ColourTransformSkipped { tile } => {
            (PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED, 0, 0, *tile)
        }
        Warning::ColourTransformDepth { tile } => {
            (PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH, 0, 0, *tile)
        }
        Warning::TooManyVolumes { tile } => (PNJ2K_WARNING_TOO_MANY_VOLUMES, 0, 0, *tile),
        Warning::ProgressionSampling { tile } => (PNJ2K_WARNING_PROGRESSION_SAMPLING, 0, 0, *tile),
        Warning::HtNotDeclared => (PNJ2K_WARNING_HT_NOT_DECLARED, 0, 0, 0),
        Warning::ProfileRestriction { .. } => (PNJ2K_WARNING_PROFILE_RESTRICTION, 0, 0, 0),
        Warning::HtRestriction { .. } => (PNJ2K_WARNING_HT_RESTRICTION, 0, 0, 0),
        Warning::MissingBox { kind } => {
            (PNJ2K_WARNING_MISSING_BOX, u32::from_be_bytes(*kind), 0, 0)
        }
        Warning::MisplacedBox { kind, offset } => (
            PNJ2K_WARNING_MISPLACED_BOX,
            u32::from_be_bytes(*kind),
            at(offset),
            0,
        ),
        Warning::InvalidBox { kind, offset } => (
            PNJ2K_WARNING_INVALID_BOX,
            u32::from_be_bytes(*kind),
            at(offset),
            0,
        ),
        // A variant added to the library before it is given a C kind here
        // (`tests::every_warning_has_a_kind_of_its_own` fails until it is):
        // the message names it.
        _ => (PNJ2K_WARNING_OTHER, 0, 0, 0),
    }
}

/// Fills `out` with the reach of the last successful decode, or reach, on
/// `dec`.
///
/// Fails with `PNJ2K_INVALID_ARGUMENT` where its last call was neither. Keeps
/// no message of its own failure.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new`; `out` is NULL or
/// points to a `pnj2k_reach` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decoder_reach(
    dec: *const pnj2k_decoder,
    out: *mut pnj2k_reach,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let d = unsafe { dec.as_ref() }.ok_or_else(|| arg("the decoder is NULL"))?;
        let reach = d
            .reach
            .as_ref()
            .ok_or_else(|| arg("the decoder's last call gave no reach"))?;
        // SAFETY: as this function's contract.
        unsafe { write_out(out, &reach_out(reach)) }
    })
}

/// A reach as C sees it.
pub(crate) fn reach_out(r: &Reach) -> pnj2k_reach {
    let mut layers = [0; PNJ2K_REACH_LEVELS];
    // The entries that mean anything run from the first the reach counts,
    // the levels a decode discarded, to the last.
    let mut first = None;
    let mut levels = 0;
    for (i, slot) in layers.iter_mut().enumerate() {
        match r.layers(i as u8) {
            Some(l) => {
                *slot = l;
                first.get_or_insert(i);
                levels = i + 1;
            }
            None if first.is_some() => break,
            None => {}
        }
    }
    pnj2k_reach {
        struct_size: size_of::<pnj2k_reach>(),
        levels: levels as u32,
        complete: r.is_complete(),
        first: first.unwrap_or(0) as u8,
        layers,
    }
}

/// A token that cancels the decodes given it, from any thread.
#[derive(Debug, Default)]
pub struct pnj2k_cancel {
    flag: AtomicBool,
}

/// Makes a cancellation token, lowered.
///
/// NULL only after an internal error, a panic caught at the boundary;
/// running out of memory aborts. Free it with `pnj2k_cancel_free`.
#[unsafe(no_mangle)]
pub extern "C" fn pnj2k_cancel_new() -> *mut pnj2k_cancel {
    catch(|| Box::into_raw(Box::<pnj2k_cancel>::default())).unwrap_or(ptr::null_mut())
}

/// Raises `token`: decodes given it end with `PNJ2K_CANCELLED` at their next
/// check.
///
/// Any thread may call it while they run. NULL is ignored.
///
/// # Safety
///
/// `token` is NULL or a token from `pnj2k_cancel_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_cancel_raise(token: *const pnj2k_cancel) {
    // SAFETY: as this function's contract.
    if let Some(t) = unsafe { token.as_ref() } {
        t.flag.store(true, Ordering::Relaxed);
    }
}

/// Lowers `token`, for decodes that follow. NULL is ignored.
///
/// # Safety
///
/// `token` is NULL or a token from `pnj2k_cancel_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_cancel_reset(token: *const pnj2k_cancel) {
    // SAFETY: as this function's contract.
    if let Some(t) = unsafe { token.as_ref() } {
        t.flag.store(false, Ordering::Relaxed);
    }
}

/// Whether `token` is raised; false for NULL.
///
/// # Safety
///
/// `token` is NULL or a token from `pnj2k_cancel_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_cancel_is_raised(token: *const pnj2k_cancel) -> bool {
    // SAFETY: as this function's contract.
    unsafe { token.as_ref() }.is_some_and(|t| t.flag.load(Ordering::Relaxed))
}

/// Frees a token, on any thread, once no decode given it runs. NULL is
/// ignored.
///
/// # Safety
///
/// `token` is NULL or a token from `pnj2k_cancel_new` that no decode is
/// using, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_cancel_free(token: *mut pnj2k_cancel) {
    if !token.is_null() {
        // SAFETY: as this function's contract, `token` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(token) }));
    }
}

/// The flags `pnj2k_decode_params.flags` takes.
const KNOWN_FLAGS: u32 = PNJ2K_FLIP_ROWS
    | PNJ2K_FLOATING_POINT
    | PNJ2K_FLOAT_PLANES
    | PNJ2K_SRGB
    | PNJ2K_UPSAMPLE
    | PNJ2K_INTERPOLATE;

/// A caller's decode parameters, read and checked.
pub(crate) struct Params<'a> {
    raw: pnj2k_decode_params,
    cancel: Option<&'a AtomicBool>,
    pool: Option<&'a pnj2k_pool>,
    format: Option<PixelFormat>,
}

impl<'a> Params<'a> {
    /// Reads `params`, which may be NULL for the defaults.
    ///
    /// # Safety
    ///
    /// `params` is NULL or points to a `pnj2k_decode_params` whose
    /// `struct_size` is set, whose `cancel` is NULL or a token and whose
    /// `pool` is NULL or a pool, each living for `'a`, and whose `parse`
    /// is NULL or points to a
    /// `pnj2k_parse_params` whose `struct_size` is set, which lives for
    /// `'a` too: [`parse_options`](Self::parse_options) reads it.
    pub(crate) unsafe fn read(params: *const pnj2k_decode_params) -> Result<Self, Fail> {
        let raw = if params.is_null() {
            pnj2k_decode_params {
                struct_size: size_of::<pnj2k_decode_params>(),
                parse: ptr::null(),
                cancel: ptr::null(),
                reduce: 0,
                first_component: 0,
                component_count: 0,
                format: 0,
                flags: 0,
                layers: 0,
                region_x: 0,
                region_y: 0,
                region_width: 0,
                region_height: 0,
                threads: 0,
                reserved: 0,
                pool: ptr::null(),
            }
        } else {
            // SAFETY: as this function's contract.
            unsafe { read_in(params) }?
        };
        if raw.flags & !KNOWN_FLAGS != 0 {
            return Err(arg(format!(
                "pnj2k_decode_params.flags has unknown bits 0x{:X}",
                raw.flags & !KNOWN_FLAGS
            )));
        }
        let format = match raw.format {
            0 => None,
            f => Some(pixel_format(f)?),
        };
        // SAFETY: as this function's contract.
        let cancel = unsafe { raw.cancel.as_ref() }.map(|t| &t.flag);
        // SAFETY: as this function's contract.
        let pool = unsafe { raw.pool.as_ref() };
        Ok(Self {
            raw,
            cancel,
            pool,
            format,
        })
    }

    /// The threads the decode spreads over.
    pub(crate) fn spread(&self) -> Spread<'a> {
        Spread {
            threads: self.raw.threads,
            pool: self.pool,
        }
    }

    /// The mode and limits a one-shot decode parses with.
    pub(crate) fn parse_options(&self) -> Result<(Mode, Limits), Fail> {
        // SAFETY: `read` checked `self.raw` came from a caller who promises
        // its `parse` is NULL or a `pnj2k_parse_params` with its size set.
        unsafe { parse_options(self.raw.parse) }
    }

    /// The request.
    pub(crate) fn request(&self) -> Result<DecodeRequest<'a>, Fail> {
        let p = &self.raw;
        let mut req = DecodeRequest::new()
            .reduce(u8::try_from(p.reduce).unwrap_or(u8::MAX))
            .flip_rows(p.flags & PNJ2K_FLIP_ROWS != 0)
            .fixed_point(p.flags & PNJ2K_FLOATING_POINT == 0)
            .float_planes(p.flags & PNJ2K_FLOAT_PLANES != 0)
            .srgb(p.flags & PNJ2K_SRGB != 0)
            .upsample(p.flags & PNJ2K_UPSAMPLE != 0)
            .interpolate(p.flags & PNJ2K_INTERPOLATE != 0);
        if p.first_component != 0 || p.component_count != 0 {
            let outside = || {
                Fail::from(Error::InvalidRequest(
                    "the components asked for are not in the image",
                ))
            };
            let first = u16::try_from(p.first_component).map_err(|_| outside())?;
            req = match p.component_count {
                // From the first to the image's last.
                0 => req.components(first..),
                n => {
                    let end =
                        u16::try_from(u64::from(first) + u64::from(n)).map_err(|_| outside())?;
                    req.components(first..end)
                }
            };
        }
        if let Some(f) = self.format {
            req = req.format(f);
        }
        if p.layers != 0 {
            req = req.layers(u16::try_from(p.layers).unwrap_or(u16::MAX));
        }
        if p.region_width != 0 || p.region_height != 0 {
            req = req.region(p.region_x, p.region_y, p.region_width, p.region_height);
        }
        if let Some(c) = self.cancel {
            req = req.cancel(c);
        }
        Ok(req)
    }
}

/// The mode and limits `params` asks for, NULL for the defaults.
///
/// # Safety
///
/// `params` is NULL or points to a `pnj2k_parse_params` whose
/// `struct_size` is set.
pub(crate) unsafe fn parse_options(
    params: *const pnj2k_parse_params,
) -> Result<(Mode, Limits), Fail> {
    if params.is_null() {
        return Ok((Mode::Lenient, Limits::default()));
    }
    // SAFETY: as this function's contract.
    let p = unsafe { read_in(params) }?;
    let mode = match p.mode {
        0 => Mode::Lenient,
        1 => Mode::Strict,
        m => return Err(arg(format!("mode {m} is not a pnj2k_mode"))),
    };
    let mut l = Limits::default();
    if p.max_width != 0 {
        l = l.max_width(p.max_width);
    }
    if p.max_height != 0 {
        l = l.max_height(p.max_height);
    }
    if p.max_area != 0 {
        l = l.max_area(p.max_area);
    }
    if p.max_components != 0 {
        l = l.max_components(u16::try_from(p.max_components).unwrap_or(u16::MAX));
    }
    if p.max_tiles != 0 {
        l = l.max_tiles(p.max_tiles);
    }
    if p.max_code_blocks != 0 {
        l = l.max_code_blocks(p.max_code_blocks);
    }
    if p.max_decoded_bytes != 0 {
        l = l.max_decoded_bytes(p.max_decoded_bytes);
    }
    if p.max_layout_bytes != 0 {
        l = l.max_layout_bytes(p.max_layout_bytes);
    }
    if p.max_progression_volumes != 0 {
        l = l.max_progression_volumes(p.max_progression_volumes);
    }
    Ok((mode, l))
}

fn pixel_format(v: u32) -> Result<PixelFormat, Fail> {
    Ok(match v {
        1 => PixelFormat::Gray8,
        2 => PixelFormat::GrayAlpha8,
        3 => PixelFormat::Rgb8,
        4 => PixelFormat::Rgba8,
        5 => PixelFormat::Gray16,
        6 => PixelFormat::GrayAlpha16,
        7 => PixelFormat::Rgb16,
        8 => PixelFormat::Rgba16,
        _ => return Err(arg(format!("format {v} is not a pnj2k_pixel_format"))),
    })
}

fn format_value(f: PixelFormat) -> u32 {
    use pnj2k_pixel_format::{
        PNJ2K_FORMAT_AUTO, PNJ2K_FORMAT_GRAY_ALPHA8, PNJ2K_FORMAT_GRAY_ALPHA16, PNJ2K_FORMAT_GRAY8,
        PNJ2K_FORMAT_GRAY16, PNJ2K_FORMAT_RGB8, PNJ2K_FORMAT_RGB16, PNJ2K_FORMAT_RGBA8,
        PNJ2K_FORMAT_RGBA16,
    };
    (match f {
        PixelFormat::Gray8 => PNJ2K_FORMAT_GRAY8,
        PixelFormat::GrayAlpha8 => PNJ2K_FORMAT_GRAY_ALPHA8,
        PixelFormat::Rgb8 => PNJ2K_FORMAT_RGB8,
        PixelFormat::Rgba8 => PNJ2K_FORMAT_RGBA8,
        PixelFormat::Gray16 => PNJ2K_FORMAT_GRAY16,
        PixelFormat::GrayAlpha16 => PNJ2K_FORMAT_GRAY_ALPHA16,
        PixelFormat::Rgb16 => PNJ2K_FORMAT_RGB16,
        PixelFormat::Rgba16 => PNJ2K_FORMAT_RGBA16,
        _ => PNJ2K_FORMAT_AUTO,
    }) as u32
}

/// An image's layout: format, size, and the bytes its rows take at their
/// stride.
struct Layout {
    format: PixelFormat,
    width: u32,
    height: u32,
    stride: usize,
    needed: usize,
}

/// The layout of a decode of `req` into a buffer of `stride` bytes per
/// row, 0 for packed rows.
fn layout(cs: &Codestream, req: &DecodeRequest<'_>, stride: usize) -> Result<Layout, Fail> {
    let shape = cs.decoded_shape(req)?;
    let (format, width, height) = (shape.format, shape.width, shape.height);
    let sample = (format.bits() / 8) as usize;
    let rows = Rows::new(
        width,
        format.channels() * sample,
        height,
        stride,
        Side::Output,
    )?;
    if sample == 2 && !rows.stride.is_multiple_of(2) {
        return Err(arg(format!(
            "the stride is {} bytes, odd for a 16-bit format",
            rows.stride
        )));
    }
    Ok(Layout {
        format,
        width,
        height,
        stride: rows.stride,
        needed: rows.needed,
    })
}

/// Fills `out`'s width, height, format, stride and size as a decode of
/// `req` would, leaving its pixels.
///
/// # Safety
///
/// `out` is NULL or points to a `pnj2k_image` whose `struct_size` is set.
pub(crate) unsafe fn image_info(
    cs: &Codestream,
    req: &DecodeRequest<'_>,
    out: *mut pnj2k_image,
) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    let mut image = unsafe { read_in(out) }?;
    let l = layout(cs, req, image.stride)?;
    image.width = l.width;
    image.height = l.height;
    image.format = format_value(l.format);
    image.stride = l.stride;
    image.size = l.needed;
    // SAFETY: as this function's contract.
    unsafe { write_out(out, &image) }
}

/// Decodes `req` into the image at `out`: the caller's buffer, or one the
/// decoder's allocator gives.
///
/// # Safety
///
/// `out` is NULL or points to a `pnj2k_image` whose `struct_size` is set,
/// and whose `pixels` are NULL or `size` writable bytes that nothing else
/// reads or writes during the call.
pub(crate) unsafe fn decode_image(
    d: &mut pnj2k_decoder,
    cs: &Codestream,
    data: &[u8],
    req: DecodeRequest<'_>,
    over: Spread<'_>,
    out: *mut pnj2k_image,
) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    let mut image = unsafe { read_in(out) }?;
    refuse_allocated(&image)?;
    let l = layout(cs, &req, image.stride)?;
    let mut req = req.format(l.format);
    let mut share = None;
    if let Some(executor) = d.threads.executor(over, &mut share) {
        req = req.parallel_in(executor);
    }
    let owned = image.pixels.is_null();
    // Pixels the decoder allocates go back to the allocator unless the
    // decode succeeds: where it fails, and where it panics.
    let mut unowned = None;
    let (pixels, capacity) = if owned {
        // The pixels are the decode's output, which the codestream's limit
        // on decoded bytes counts: rows it does not allow, at this stride,
        // are refused before the allocator is asked for them. The decode
        // then counts its working memory beside them.
        let limit = cs.limits().max_decoded_bytes;
        if l.needed as u64 > limit {
            return Err(Fail::Codec(pnj2k::Error::LimitExceeded {
                what: "decoded bytes",
                value: l.needed as u64,
                limit,
            }));
        }
        let capacity = l.needed.max(1);
        let made = unowned.insert(Unowned::new(d.alloc, capacity)?);
        // Zeroed before any of it is read as samples: an allocator gives
        // memory that holds anything, a decode writes a row's samples and
        // leaves what lies between rows, and the caller is handed it all.
        // SAFETY: the allocator gave `capacity` writable bytes.
        unsafe { ptr::write_bytes(made.ptr(), 0, capacity) };
        (made.ptr(), capacity)
    } else {
        if image.size < l.needed {
            return Err(Fail::TooSmall(format!(
                "the buffer is {} bytes; the image needs {}",
                image.size, l.needed
            )));
        }
        if overlap(image.pixels, l.needed, data.as_ptr(), data.len()) {
            return Err(arg("the pixels overlap the data"));
        }
        if l.format.bits() == 16 && !image.pixels.addr().is_multiple_of(align_of::<u16>()) {
            return Err(arg("the pixels are not aligned to 2 for a 16-bit format"));
        }
        (image.pixels, 0)
    };
    let decoded = if l.format.bits() == 8 {
        // SAFETY: `pixels` holds at least `needed` writable bytes, zeroed
        // from the allocator or as the caller promises, that overlap
        // nothing else this call reads.
        let buf = unsafe { slice::from_raw_parts_mut(pixels, l.needed) };
        d.decoder.decode_into(
            cs,
            data,
            &req,
            ImageMut::new(buf, l.width, l.height, l.stride),
        )
    } else {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "the alignment is checked above, or is the allocator's"
        )]
        // SAFETY: as above; `pixels` is aligned to 2 (checked, or from the
        // allocator's alignment) and `needed` is even, the stride and a
        // row both being.
        let buf = unsafe { slice::from_raw_parts_mut(pixels.cast::<u16>(), l.needed / 2) };
        d.decoder.decode_into(
            cs,
            data,
            &req,
            ImageMut::new_u16(buf, l.width, l.height, l.stride / 2),
        )
    };
    let decoded = decoded?;
    d.record(decoded.warnings(), Some(decoded.reach().clone()));
    image.pixels = pixels;
    if owned {
        image.size = l.needed;
    }
    image.capacity = capacity;
    image.stride = l.stride;
    image.width = l.width;
    image.height = l.height;
    image.format = format_value(decoded.format());
    (image.release, image.release_user) = if owned {
        d.alloc.release()
    } else {
        (None, ptr::null_mut())
    };
    // SAFETY: as this function's contract; `read_in` read the same struct.
    unsafe { write_out(out, &image) }?;
    // The image holds the pixels from here. Nothing after this fails, so a
    // call that fails has given them back.
    if let Some(made) = unowned {
        made.keep();
    }
    Ok(())
}

/// Refuses an image whose pixels the decoder allocated, which a call that
/// fills the caller's buffer would otherwise lose.
pub(crate) fn refuse_allocated(image: &pnj2k_image) -> Result<(), Fail> {
    if image.release.is_some() && !image.pixels.is_null() {
        return Err(arg(
            "the image holds pixels a decode allocated: free them with pnj2k_image_free first",
        ));
    }
    Ok(())
}

/// Parses `data` and decodes it into `out` in one call.
///
/// It gives what `pnj2k_codestream_parse` with `params->parse` followed by
/// `pnj2k_codestream_decode` gives. For small raw codestreams, `dec` keeps
/// the parsed codestream (its comments and, from the second decode on, up to
/// 4 KiB of the input's first bytes) between one-shot calls so subsequent
/// calls with the same mode and limits reuse it as
/// `pnj2k_codestream_parse_again` does until replaced or `pnj2k_decoder_free`.
///
/// `params` may be NULL for the defaults: the whole image, every component,
/// at full resolution, in the format its components suggest.
///
/// To decode into a buffer of its own, the caller sets `out->pixels`,
/// `out->size` and, unless rows are packed, `out->stride`. With
/// `out->pixels` NULL, the decoder allocates the pixels from its allocator,
/// and `pnj2k_image_free` frees them. Pixels it allocates count toward
/// `max_decoded_bytes` in rows `out->stride` apart, and more of them are
/// `PNJ2K_LIMIT_EXCEEDED` before the allocator is asked; the bytes a stride
/// leaves between rows are zero. An image holding pixels the decoder
/// allocated (`pixels` and `release` set) is refused with
/// `PNJ2K_INVALID_ARGUMENT` until they are freed.
///
/// The decode sets `out`'s width, height, format, stride, capacity,
/// release and release_user (NULL for the caller's buffer), and its pixels
/// and size where it allocated them. On failure `out` is unchanged, but the
/// caller's pixels may be partly written.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new` that no other
/// thread is using; `data` points to `len` readable bytes, or is NULL with
/// `len` 0; `params` is NULL or points to a `pnj2k_decode_params` whose
/// `struct_size` is set and whose pointers are NULL or valid; `out` is NULL
/// or points to a `pnj2k_image` whose `struct_size` is set, and whose
/// `pixels` are NULL or `size` writable bytes nothing else uses during the
/// call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decode(
    dec: *mut pnj2k_decoder,
    data: *const u8,
    len: usize,
    params: *const pnj2k_decode_params,
    out: *mut pnj2k_image,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(dec, |d| {
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let (mode, limits) = params.parse_options()?;
            let cs = d.parse_one_shot(data, mode, limits)?;
            let res = params
                .request()
                .and_then(|req| decode_image(d, &cs, data, req, params.spread(), out));
            d.keep_codestream(cs);
            res
        })
    }
}

/// Frees the pixels a decode allocated.
///
/// The pixels, `capacity` bytes, are freed through the function in
/// `image->release`, and `pixels`, `size`, `stride`, `capacity`, `release`
/// and `release_user` are cleared, so that the image can be handed to
/// another decode as it is, whatever that decode's row. Pixels in the
/// caller's own buffer are left alone, and only `release` and
/// `release_user` cleared. It needs no decoder, runs on any thread, and
/// ignores NULL and an image whose `struct_size` it does not take. Fields
/// a later header's struct holds past this library's are neither read nor
/// written.
///
/// # Safety
///
/// `image` is NULL or points to a `pnj2k_image` a decode filled in, its
/// pixels not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_image_free(image: *mut pnj2k_image) {
    let _ = catch(|| {
        // SAFETY: as this function's contract.
        let Ok(mut img) = (unsafe { read_known(image) }) else {
            return;
        };
        if let Some(release) = img.release
            && !img.pixels.is_null()
            && img.capacity != 0
        {
            // SAFETY: a decode set `release` to the allocator that gave
            // `pixels` for `capacity` bytes at `PNJ2K_ALIGNMENT`, and no call
            // since changed either.
            unsafe {
                release(
                    img.release_user,
                    img.pixels.cast(),
                    img.capacity,
                    PNJ2K_ALIGNMENT,
                );
            };
            img.pixels = ptr::null_mut();
            img.size = 0;
            // The stride was this image's row. Left set, the next decode
            // would take it for the stride its caller asks for, and refuse
            // an image with a longer row.
            img.stride = 0;
            img.capacity = 0;
        }
        img.release = None;
        img.release_user = ptr::null_mut();
        // SAFETY: as this function's contract; `read_known` read the same
        // struct.
        let _ = unsafe { write_known(image, &img) };
    });
}

/// The planes of a decode: one per component, at its own size, precision
/// and signedness.
///
/// An opaque handle: any number of threads may read it at once, and it is
/// freed once, on any thread, with `pnj2k_planes_free`, which gives the
/// samples back to the decoder's allocator. It outlives its decoder.
#[derive(Debug)]
pub struct pnj2k_planes {
    planes: Vec<pnj2k_plane>,
    /// The bytes each plane's samples took from `alloc`, 0 where they lie
    /// in `kept` or the plane is empty.
    sizes: Vec<usize>,
    alloc: Allocator,
    /// The decode's own planes whose samples are handed out where they lie.
    _kept: Vec<Plane>,
}

impl Drop for pnj2k_planes {
    fn drop(&mut self) {
        for (plane, &size) in self.planes.iter().zip(&self.sizes) {
            if size != 0 {
                // SAFETY: the allocator gave these samples for `size` bytes
                // in `planes_out`, and only this frees them.
                unsafe { self.alloc.free(plane.samples.cast_mut().cast(), size) };
            }
        }
    }
}

/// The samples of a plane: their type, where they start, and their bytes.
fn samples_of(s: &Samples) -> (pnj2k_sample_type, *const u8, usize) {
    use pnj2k_sample_type::{
        PNJ2K_SAMPLES_F32, PNJ2K_SAMPLES_F64, PNJ2K_SAMPLES_I32, PNJ2K_SAMPLES_I64,
    };
    match s {
        Samples::I32(v) => (PNJ2K_SAMPLES_I32, v.as_ptr().cast(), size_of_val(&**v)),
        Samples::I64(v) => (PNJ2K_SAMPLES_I64, v.as_ptr().cast(), size_of_val(&**v)),
        Samples::F32(v) => (PNJ2K_SAMPLES_F32, v.as_ptr().cast(), size_of_val(&**v)),
        Samples::F64(v) => (PNJ2K_SAMPLES_F64, v.as_ptr().cast(), size_of_val(&**v)),
        _ => unreachable!("a sample type this API does not name"),
    }
}

/// Hands a decode's planes out, their samples on `PNJ2K_ALIGNMENT`.
///
/// With the system allocator a plane is handed out where it lies, where
/// that is on the alignment: the allocator is asked only for the alignment
/// of a sample, and gives a small plane no more. Any other plane, and
/// every plane with the caller's allocator, is copied into memory the
/// decoder's allocator gives.
///
/// A copy is made while the plane it copies is still held, and each plane
/// is let go once copied, so the most held at once is every plane and the
/// largest of those copied again. That counts toward `max_decoded_bytes`,
/// as the planes did while they were decoded: where it is more, nothing is
/// asked of the allocator.
fn planes_out(
    planes: Planes,
    alloc: Allocator,
    max_decoded_bytes: u64,
) -> Result<pnj2k_planes, Fail> {
    let in_place = |src: *const u8| !alloc.custom && src.addr().is_multiple_of(PNJ2K_ALIGNMENT);
    let (mut held, mut copied) = (0u64, 0u64);
    for p in planes.planes() {
        let (_, src, size) = samples_of(p.samples());
        held = held.saturating_add(size as u64);
        if !in_place(src) {
            copied = copied.max(size as u64);
        }
    }
    let held = held.saturating_add(copied);
    if copied != 0 && held > max_decoded_bytes {
        return Err(Fail::Codec(pnj2k::Error::LimitExceeded {
            what: "decoded bytes",
            value: held,
            limit: max_decoded_bytes,
        }));
    }
    let count = planes.planes().len();
    let mut out = pnj2k_planes {
        planes: Vec::with_capacity(count),
        sizes: Vec::with_capacity(count),
        alloc,
        _kept: Vec::new(),
    };
    let mut kept = Vec::with_capacity(count);
    for p in planes.into_planes() {
        let (kind, src, size) = samples_of(p.samples());
        if size == 0 {
            out.planes.push(plane_out(&p, kind, ptr::null()));
            out.sizes.push(0);
        } else if in_place(src) {
            out.planes.push(plane_out(&p, kind, src));
            out.sizes.push(0);
            // Moving the plane leaves its samples where they are.
            kept.push(p);
        } else {
            let dst = alloc.alloc(size)?;
            // SAFETY: `src` holds the plane's `size` bytes; the allocator
            // gave `dst` that many; they do not overlap.
            unsafe { ptr::copy_nonoverlapping(src, dst, size) };
            out.planes.push(plane_out(&p, kind, dst));
            out.sizes.push(size);
            // The plane copied goes here, before the next is copied.
        }
    }
    #[expect(
        clippy::used_underscore_binding,
        reason = "held, never read: it keeps alive the samples the planes point into"
    )]
    {
        out._kept = kept;
    };
    Ok(out)
}

fn plane_out(p: &Plane, kind: pnj2k_sample_type, samples: *const u8) -> pnj2k_plane {
    let sample = match kind {
        pnj2k_sample_type::PNJ2K_SAMPLES_I32 | pnj2k_sample_type::PNJ2K_SAMPLES_F32 => 4,
        _ => 8,
    };
    let (x0, y0) = p.origin();
    pnj2k_plane {
        struct_size: size_of::<pnj2k_plane>(),
        samples: samples.cast(),
        stride: p.width() as usize * sample,
        width: p.width(),
        height: p.height(),
        x0,
        y0,
        precision: p.precision().into(),
        sample_type: kind as u32,
        is_signed: p.signed(),
        reserved: [0; 7],
    }
}

/// Decodes `req` into planes and writes them to `out`, which the caller
/// has set to NULL.
///
/// # Safety
///
/// `out` is NULL or points to a writable `pnj2k_planes*`.
pub(crate) unsafe fn decode_planes(
    d: &mut pnj2k_decoder,
    cs: &Codestream,
    data: &[u8],
    req: DecodeRequest<'_>,
    over: Spread<'_>,
    out: *mut *mut pnj2k_planes,
) -> Result<(), Fail> {
    if out.is_null() {
        return Err(arg("the pnj2k_planes* pointer is NULL"));
    }
    let mut req = req;
    let mut share = None;
    if let Some(executor) = d.threads.executor(over, &mut share) {
        req = req.parallel_in(executor);
    }
    let planes = d.decoder.decode_planes(cs, data, &req)?;
    d.record(planes.warnings(), Some(planes.reach().clone()));
    let handed = planes_out(planes, d.alloc, cs.limits().max_decoded_bytes)?;
    // SAFETY: as this function's contract.
    unsafe { out.write(Box::into_raw(Box::new(handed))) };
    Ok(())
}

/// Parses `data` and decodes it into one plane per component.
///
/// As `pnj2k_decode`, `dec` keeps a small raw codestream parse (its comments
/// and, from the second decode on, up to 4 KiB of the input's first bytes)
/// between one-shot calls when mode and limits match, until replaced or
/// `pnj2k_decoder_free`.
///
/// Each component keeps its precision and signedness, without scaling to a
/// pixel format. Planes use the component's size, or the image's size with
/// `PNJ2K_UPSAMPLE`. Samples of the reversible wavelet are exact, but for
/// those `PNJ2K_INTERPOLATE` makes between a component's own. The
/// irreversible wavelet of components of up to 8 bits runs in 16-bit fixed
/// point unless `PNJ2K_FLOATING_POINT` asks for floating point, but for
/// those that flag's description names, a component whose packets read hold
/// fine data, an image's alpha, a component with no level synthesised and
/// an image of 32 by 32 pixels or fewer among them, which run in floating
/// point either way.
/// A `format`, `PNJ2K_FLIP_ROWS` and `PNJ2K_SRGB`, which only pixels have,
/// are `PNJ2K_INVALID_REQUEST`.
/// `*out` is set to the planes, or to NULL on every failure; free them with
/// `pnj2k_planes_free`.
///
/// # Safety
///
/// As `pnj2k_decode`, `out` NULL or pointing to a writable
/// `pnj2k_planes*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_decode_planes(
    dec: *mut pnj2k_decoder,
    data: *const u8,
    len: usize,
    params: *const pnj2k_decode_params,
    out: *mut *mut pnj2k_planes,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        clear_out(out);
        with(dec, |d| {
            let data = bytes(data, len)?;
            let params = Params::read(params)?;
            let (mode, limits) = params.parse_options()?;
            let cs = d.parse_one_shot(data, mode, limits)?;
            let res = params
                .request()
                .and_then(|req| decode_planes(d, &cs, data, req, params.spread(), out));
            d.keep_codestream(cs);
            res
        })
    }
}

/// The number of planes; 0 for NULL.
///
/// # Safety
///
/// `planes` is NULL or planes from a decode, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_planes_count(planes: *const pnj2k_planes) -> usize {
    // SAFETY: as this function's contract.
    unsafe { planes.as_ref() }.map_or(0, |p| p.planes.len())
}

/// Fills `out` with plane `index`, whose samples are valid until the planes
/// are freed.
///
/// Any number of threads may call it at once.
///
/// # Safety
///
/// `planes` is NULL or planes from a decode, not yet freed; `out` is NULL
/// or points to a `pnj2k_plane` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_planes_get(
    planes: *const pnj2k_planes,
    index: usize,
    out: *mut pnj2k_plane,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let p = unsafe { planes.as_ref() }.ok_or_else(|| arg("the planes are NULL"))?;
        let plane = p.planes.get(index).ok_or_else(|| {
            arg(format!(
                "plane {index} of {} does not exist",
                p.planes.len()
            ))
        })?;
        // SAFETY: as this function's contract.
        unsafe { write_out(out, plane) }
    })
}

/// Frees planes and their samples, through the decoder's allocator.
///
/// It needs no decoder and runs on any thread, once no other thread reads the
/// planes. NULL is ignored.
///
/// # Safety
///
/// `planes` is NULL or planes from a decode, not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_planes_free(planes: *mut pnj2k_planes) {
    if !planes.is_null() {
        // SAFETY: as this function's contract, `planes` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(planes) }));
    }
}
