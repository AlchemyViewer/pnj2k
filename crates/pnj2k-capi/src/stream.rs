//! Streams: a file parsed as its bytes arrive, and the next file after it.

use std::ptr;

use pnj2k::{ParseOptions, Stream, StreamState};

use crate::codestream::pnj2k_codestream;
use crate::decoder::{parse_options, pnj2k_decoder};
use crate::ffi::{arg, bytes, catch, with};
use crate::types::{pnj2k_parse_params, pnj2k_status, pnj2k_stream_state};

/// A file parsed as its bytes arrive, and the next file after it.
///
/// A program that fetches a file piece by piece hands `pnj2k_stream_update`
/// everything that has come so far each time more arrives, and decodes from
/// `pnj2k_stream_codestream`. The stream chooses among the calls it would
/// otherwise make itself: `pnj2k_codestream_parse`,
/// `pnj2k_codestream_parse_main_header`, `pnj2k_codestream_extend` and
/// `pnj2k_codestream_parse_again`.
///
/// It holds no reference to the data and keeps no copy of the file, so the
/// buffer may move between calls. Any number of threads may use its
/// codestream at once, and ask its state; updating, resetting or freeing it
/// needs it alone. It outlives the decoders it is updated with, and may be
/// freed on any thread.
#[derive(Debug)]
pub struct pnj2k_stream {
    stream: Stream,
}

/// Makes a stream, waiting for a file's first bytes.
///
/// `params` gives the mode and limits every file is parsed with, NULL for
/// lenient mode and the default limits.
///
/// Returns NULL where `params` is malformed (a wrong `struct_size`, a mode
/// that is no `pnj2k_mode`), or after an internal error, a panic caught at
/// the boundary. Free the stream with `pnj2k_stream_free`.
///
/// # Safety
///
/// `params` is NULL or points to a `pnj2k_parse_params` whose `struct_size`
/// is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_new(params: *const pnj2k_parse_params) -> *mut pnj2k_stream {
    catch(|| {
        // SAFETY: as this function's contract.
        let (mode, limits) = unsafe { parse_options(params) }.ok()?;
        let stream = Stream::new(ParseOptions::new().mode(mode).limits(limits));
        Some(Box::into_raw(Box::new(pnj2k_stream { stream })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// Frees a stream, and with it its codestream. NULL is ignored.
///
/// # Safety
///
/// `stream` is NULL or a stream from `pnj2k_stream_new` that no thread is
/// using, nor its codestream, neither used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_free(stream: *mut pnj2k_stream) {
    if !stream.is_null() {
        // SAFETY: as this function's contract, `stream` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(stream) }));
    }
}

/// Parses `data`, the file from its first byte as far as it has come.
///
/// Data that ends before the main header does is not a failure: the call
/// succeeds, and the stream waits for more. `pnj2k_stream_codestream` then
/// says whether there is anything to decode. `dec` keeps the failure's
/// message, and the parse's warnings.
///
/// On failure, a panic's included, the stream stays as it was: it keeps its
/// state and its codestream, which still decodes the data of the last
/// update that succeeded or a longer prefix of the file, and the next update
/// tries again. In lenient mode a failure the file is to blame for is nearly
/// always final: stop fetching, and `pnj2k_stream_reset` for the next file.
/// `PNJ2K_DATA_MISMATCH`, where `data` does not begin with the data of the
/// last update that succeeded, is not the file's fault.
///
/// Strict mode judges each update's data as if it were the whole file, so an
/// update whose data ends inside the packet data of a tile-part that gives
/// its length is `PNJ2K_STRICT`, which more of the file may clear. Where the
/// data ends anywhere else before the file does, the stream waits: in a
/// tile-part of length 0, too, which runs to the end of the codestream.
///
/// The codestream `pnj2k_stream_codestream` gave before the call, and
/// comments read from it, are no longer valid after it.
///
/// # Safety
///
/// `dec` is NULL or a decoder from `pnj2k_decoder_new` that no other thread
/// is using; `stream` is NULL or a stream from `pnj2k_stream_new`, not yet
/// freed, that no other thread is using, nor its codestream; `data` points
/// to `len` readable bytes, or is NULL with `len` 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_update(
    dec: *mut pnj2k_decoder,
    stream: *mut pnj2k_stream,
    data: *const u8,
    len: usize,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(dec, |d| {
            let s = stream.as_mut().ok_or_else(|| arg("the stream is NULL"))?;
            let s = &mut s.stream;
            s.update(bytes(data, len)?)?;
            d.record(s.codestream().map_or(&[], |cs| cs.warnings()), None);
            Ok(())
        })
    }
}

/// Begins another file, with the same mode and limits.
///
/// The stream waits again, and the next `pnj2k_stream_update` takes the new
/// file from its first byte. It keeps the memory of the last file's parse,
/// and takes its main header again where the next file begins with the same
/// one, as `pnj2k_codestream_parse_again` does: a program that decodes one
/// texture after another keeps one stream for them all. NULL is ignored.
///
/// The codestream `pnj2k_stream_codestream` gave before the call, and
/// comments read from it, are no longer valid after it.
///
/// # Safety
///
/// `stream` is NULL or a stream from `pnj2k_stream_new`, not yet freed, that
/// no other thread is using, nor its codestream.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_reset(stream: *mut pnj2k_stream) {
    // SAFETY: as this function's contract.
    if let Some(s) = unsafe { stream.as_mut() } {
        let _ = catch(|| s.stream.reset());
    }
}

/// How far the parse of the stream's file has come, a `pnj2k_stream_state`:
/// what the last `pnj2k_stream_update` that succeeded left.
///
/// `PNJ2K_STREAM_WAITING` for NULL.
///
/// # Safety
///
/// `stream` is NULL or a stream from `pnj2k_stream_new`, not yet freed, that
/// no thread is updating or resetting.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_get_state(stream: *const pnj2k_stream) -> u32 {
    // SAFETY: as this function's contract.
    let state = unsafe { stream.as_ref() }.map_or(StreamState::Waiting, |s| s.stream.state());
    state_value(state) as u32
}

/// A stream's state as C sees it.
pub(crate) fn state_value(state: StreamState) -> pnj2k_stream_state {
    match state {
        StreamState::Waiting => pnj2k_stream_state::PNJ2K_STREAM_WAITING,
        StreamState::HeaderOnly => pnj2k_stream_state::PNJ2K_STREAM_HEADER_ONLY,
        // A state this version of the API does not name would come after
        // the main header, and have a codestream to decode.
        _ => pnj2k_stream_state::PNJ2K_STREAM_PARSED,
    }
}

/// How many of the file's bytes the stream's codestream was parsed from:
/// the `len` of the last `pnj2k_stream_update` that succeeded.
///
/// 0 while the stream waits, and for NULL. A program that goes on adding to
/// its buffer after an update has failed hands a decode or a transcode these
/// first bytes of it, and not the ones the stream refused.
///
/// # Safety
///
/// As `pnj2k_stream_get_state`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_parsed_len(stream: *const pnj2k_stream) -> usize {
    // SAFETY: as this function's contract.
    unsafe { stream.as_ref() }.map_or(0, |s| s.stream.parsed_len())
}

/// The codestream parsed from the data so far, or NULL while the stream
/// waits, and for NULL.
///
/// Every function that takes a `const pnj2k_codestream *` takes it, with the
/// data last given to `pnj2k_stream_update`. The stream owns it: it is not
/// to be extended, parsed again or freed. It is valid until the next
/// `pnj2k_stream_update` or `pnj2k_stream_reset`, or the stream's free: ask
/// for it again after each update, one that failed included.
///
/// # Safety
///
/// As `pnj2k_stream_get_state`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_stream_codestream(
    stream: *const pnj2k_stream,
) -> *const pnj2k_codestream {
    // SAFETY: as this function's contract.
    unsafe { stream.as_ref() }
        .and_then(|s| s.stream.codestream())
        .map_or(ptr::null(), pnj2k_codestream::of)
}
