//! Transcoders: Part 1 codestreams to HTJ2K ones, and JP2 files to JPH
//! files, without decoding to pixels.

use std::ffi::{CString, c_char};
use std::ptr;

use pnj2k::Warning;
use pnj2k::transcode::{Layers, TranscodeParams, TranscodeReport, Transcoder};

use crate::codestream::{codestream, pnj2k_codestream};
use crate::decoder::{Spread, Threads, described, write_warning};
use crate::encoder::hand_out;
use crate::ffi::{
    Allocator, Fail, Handle, arg, bytes, catch, guard, read_in, read_known, with, write_out,
};
use crate::types::{
    pnj2k_allocator, pnj2k_buffer, pnj2k_status, pnj2k_transcode_params, pnj2k_transcode_report,
    pnj2k_warning,
};

/// A transcoder: the working memory transcodes reuse, and what its last
/// call reported.
///
/// It also holds the allocator for the bytes it hands out.
///
/// A program makes one for each thread that transcodes. It is used by one
/// thread at a time, and may be freed on any thread.
#[derive(Debug)]
pub struct pnj2k_transcoder {
    /// The transcoder, made for `params`: the Rust transcoder's parameters
    /// are its own from the start, so one is made again for a transcode
    /// that asks for others.
    transcoder: Transcoder,
    params: TranscodeParams,
    /// The threads of its own that its transcodes spread over.
    threads: Threads,
    /// The codestream a transcode writes before it is copied into memory
    /// from `alloc`, kept empty between calls for its capacity.
    bytes: Vec<u8>,
    alloc: Allocator,
    /// The last call's failure, or empty.
    error: CString,
    /// What the last transcode worked around, each with its message.
    warnings: Vec<(Warning, CString)>,
}

impl Handle for pnj2k_transcoder {
    fn forget(&mut self) {
        self.error = CString::default();
        self.warnings.clear();
    }

    fn reset(&mut self) {
        self.params = TranscodeParams::new();
        self.transcoder = Transcoder::new(self.params);
        self.threads = Threads::default();
        self.bytes = Vec::new();
    }

    fn keep(&mut self, message: CString) {
        self.error = message;
    }
}

/// Makes a transcoder.
///
/// `alloc`, which may be NULL for the system allocator, provides the
/// memory of the codestreams it hands to the caller. The transcoder keeps
/// a copy of it, so `*alloc` itself need not outlive the call.
///
/// Returns NULL where `alloc` is malformed (a wrong `struct_size`, either
/// function NULL), or after an internal error, a panic caught at the
/// boundary. Free the transcoder with `pnj2k_transcoder_free`.
///
/// # Safety
///
/// `alloc` is NULL or points to a `pnj2k_allocator` whose functions follow
/// its contract for as long as the transcoder and what it allocated live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcoder_new(
    alloc: *const pnj2k_allocator,
) -> *mut pnj2k_transcoder {
    catch(|| {
        // SAFETY: as this function's contract.
        let alloc = unsafe { Allocator::from_caller(alloc) }.ok()?;
        let params = TranscodeParams::new();
        Some(Box::into_raw(Box::new(pnj2k_transcoder {
            transcoder: Transcoder::new(params),
            params,
            threads: Threads::default(),
            bytes: Vec::new(),
            alloc,
            error: CString::default(),
            warnings: Vec::new(),
        })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// Frees a transcoder, and with it its message and warnings.
///
/// The bytes its transcodes gave stay valid. NULL is ignored.
///
/// # Safety
///
/// `tr` is NULL or a transcoder from `pnj2k_transcoder_new`, not used
/// again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcoder_free(tr: *mut pnj2k_transcoder) {
    if !tr.is_null() {
        // SAFETY: as this function's contract, `tr` came from
        // `Box::into_raw` and is freed once.
        let _ = catch(|| drop(unsafe { Box::from_raw(tr) }));
    }
}

/// The message of the last call on `tr` that failed.
///
/// It is an empty string after a call that succeeded. It is valid until
/// the next transcode on `tr`, or its free. For NULL, the static string
/// "the transcoder is NULL": the failure of a call given a NULL
/// transcoder.
///
/// # Safety
///
/// `tr` is NULL or a transcoder from `pnj2k_transcoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcoder_last_error(tr: *const pnj2k_transcoder) -> *const c_char {
    // SAFETY: as this function's contract.
    match unsafe { tr.as_ref() } {
        Some(t) => t.error.as_ptr(),
        None => c"the transcoder is NULL".as_ptr(),
    }
}

/// The parameters `params` describes, or the defaults where it is NULL,
/// and the threads it asks the transcode to spread over: the caller's
/// alone where it is NULL.
///
/// # Safety
///
/// As `read_in`; `params->pool` is NULL or a pool that lives for `'a`.
unsafe fn transcode_params<'a>(
    params: *const pnj2k_transcode_params,
) -> Result<(TranscodeParams, Spread<'a>), Fail> {
    if params.is_null() {
        return Ok((TranscodeParams::new(), Spread::new(0, None)));
    }
    // SAFETY: as this function's contract.
    let p = unsafe { read_in(params) }?;
    // SAFETY: as this function's contract.
    let over = Spread::new(p.threads, unsafe { p.pool.as_ref() });
    let layers = match p.layers {
        0 => Layers::One,
        1 => Layers::Kept,
        2 => Layers::Exact,
        l => return Err(arg(format!("layers {l} is not a pnj2k_transcode_layers"))),
    };
    // 0 is no bound; a value the codec refuses (outside 8 to 74) is its to
    // refuse, as an invalid request, and one past a byte is past the
    // field's range.
    let bound = match p.magnitude_bound {
        0 => None,
        b => Some(
            u8::try_from(b).map_err(|_| arg(format!("magnitude_bound is {b}, past its range")))?,
        ),
    };
    Ok((
        TranscodeParams::new().layers(layers).magnitude_bound(bound),
        over,
    ))
}

/// A report as C sees it.
fn report_out(r: &TranscodeReport) -> pnj2k_transcode_report {
    pnj2k_transcode_report {
        struct_size: size_of::<pnj2k_transcode_report>(),
        code_blocks: r.code_blocks,
        passes_dropped: r.passes_dropped,
        code_blocks_dropping: r.code_blocks_dropping,
        extra_ht_sets: r.extra_ht_sets,
        code_blocks_inexact: r.code_blocks_inexact,
        layers_held: r.layers_held.into(),
        layers: r.layers.into(),
        magnitude_bound: r.magnitude_bound.into(),
        repairs: r.repairs.bits(),
    }
}

/// Converts the Part 1 codestream `cs`, parsed from `data`, to HTJ2K, and
/// writes it to `out`. A JP2 file becomes a JPH file.
///
/// The output decodes to the same samples as the input, unless `params` sets a
/// magnitude bound. It is never decoded to pixels, so this is faster than a
/// decode and an encode.
///
/// - `data` is the data that the codestream was parsed from, or a longer
///   prefix of it.
/// - `params` may be NULL for the defaults: one quality layer, on the caller's
///   thread. The bytes are the same on any number of threads.
/// - `out` receives the bytes, from the transcoder's allocator. Free them with
///   `pnj2k_buffer_free`. The call sets its `data`, `len`, `capacity`,
///   `release` and `release_user`.
/// - `report` may be NULL. Otherwise it is filled with what the transcode did.
///
/// A prefix of a codestream gives the quality layers it holds whole. One that
/// holds none is `PNJ2K_INVALID_REQUEST`. An input that is HTJ2K already comes
/// back unchanged (`PNJ2K_TRANSCODE_PASSED_THROUGH`).
///
/// # Damaged input
///
/// The transcode keeps the mode that the codestream was parsed in:
///
/// - Strict: it refuses whatever a strict decode refuses, with `PNJ2K_STRICT`.
/// - Lenient: it succeeds wherever a lenient decode does, and the output
///   decodes to the samples that decode gives, at every resolution and in every
///   layer it keeps. A problem is repaired where that leaves the samples alone,
///   so that the output conforms. Otherwise it is carried into the output,
///   which a strict decode then refuses. `report->repairs` says which, and the
///   transcoder keeps the decode's warnings.
///
/// # Limits and failures
///
/// The codestream's limits hold, and its `max_decoded_bytes` bounds what the
/// transcode writes too.
///
/// `out` is checked first. If both its `data` and `release` are set, it still
/// holds bytes of the library's, and the call returns
/// `PNJ2K_INVALID_ARGUMENT`. Free it with `pnj2k_buffer_free` before using it
/// again. A failure leaves `out` and `report` unchanged, and `tr` keeps its
/// message.
///
/// # Safety
///
/// `tr` is NULL or a transcoder from `pnj2k_transcoder_new` that no other
/// thread is using; `cs` is NULL or a codestream from
/// `pnj2k_codestream_parse` or `pnj2k_codestream_parse_main_header`, not
/// yet freed, that no thread is extending or parsing again; `data` points
/// to `len` readable bytes, or is NULL with `len` 0; `params` is NULL or
/// points to a `pnj2k_transcode_params` whose `struct_size` is set and
/// whose `pool` is NULL or a pool from `pnj2k_pool_new`; `out` is NULL or
/// points to a `pnj2k_buffer` whose `struct_size` is set; `report` is NULL
/// or points to a `pnj2k_transcode_report` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcode(
    tr: *mut pnj2k_transcoder,
    cs: *const pnj2k_codestream,
    data: *const u8,
    len: usize,
    params: *const pnj2k_transcode_params,
    out: *mut pnj2k_buffer,
    report: *mut pnj2k_transcode_report,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(tr, |t| {
            // `out` and `report` first, so that a transcode whose bytes or
            // report have nowhere to go does no work, and one that succeeds
            // writes both.
            let held = read_in(out)?;
            if held.release.is_some() && !held.data.is_null() {
                return Err(arg(
                    "out holds bytes the library allocated: free them with pnj2k_buffer_free \
                     first",
                ));
            }
            if !report.is_null() {
                read_known(report)?;
            }
            let cs = codestream(cs)?;
            let data = bytes(data, len)?;
            let (params, over) = transcode_params(params)?;
            if params != t.params {
                t.transcoder = Transcoder::new(params);
                t.params = params;
            }
            let mut share = None;
            let executor = t.threads.executor(over, &mut share);
            let transcoded = match executor {
                Some(on) => t.transcoder.on(on).transcode_into(cs, data, &mut t.bytes),
                None => t.transcoder.transcode_into(cs, data, &mut t.bytes),
            };
            let handed = transcoded
                .map_err(Fail::from)
                .and_then(|r| hand_out(&t.alloc, &t.bytes, out).map(|()| r));
            t.bytes.clear();
            let r = handed?;
            if !report.is_null() {
                // Its size was taken above, so the write does not fail.
                write_out(report, &report_out(&r))?;
            }
            // What a lenient decode of the input warns of, in its order;
            // none for a strict transcode.
            t.warnings = described(&r.warnings);
            Ok(())
        })
    }
}

/// How many warnings the last successful transcode on `tr` reported.
///
/// They are what a lenient decode of the input warns of, of the layers the
/// transcode keeps, in the order the decode gives them: the parse's, then
/// each tile's, each once and no more than 256; of what they say,
/// `pnj2k_transcode_report.repairs` gives what the transcode repaired or
/// carried. None for a codestream parsed in strict mode, whose transcode
/// refuses whatever a strict decode would warn of. A tile's warnings of
/// its code-blocks come in the order the tile lays the blocks out, which
/// may take two kinds the other way round from a decode's. 0 after a call
/// that failed, and for NULL.
///
/// # Safety
///
/// `tr` is NULL or a transcoder from `pnj2k_transcoder_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcoder_warning_count(tr: *const pnj2k_transcoder) -> usize {
    // SAFETY: as this function's contract.
    unsafe { tr.as_ref() }.map_or(0, |t| t.warnings.len())
}

/// Fills `out` with warning `index` of the last successful transcode on
/// `tr`, as `pnj2k_decoder_warning` fills a decode's.
///
/// Its message is valid until the next transcode on `tr`, or its free.
/// Keeps no message of its own failure.
///
/// # Safety
///
/// `tr` is NULL or a transcoder from `pnj2k_transcoder_new`; `out` is NULL
/// or points to a `pnj2k_warning` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcoder_warning(
    tr: *const pnj2k_transcoder,
    index: usize,
    out: *mut pnj2k_warning,
) -> pnj2k_status {
    guard(|| {
        // SAFETY: as this function's contract.
        let t = unsafe { tr.as_ref() }.ok_or_else(|| arg("the transcoder is NULL"))?;
        // SAFETY: as this function's contract.
        unsafe { write_warning(&t.warnings, index, out) }
    })
}
