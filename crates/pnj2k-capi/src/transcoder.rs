//! Transcoders: Part 1 codestreams to HTJ2K ones, and JP2 files to JPH
//! files, without decoding to pixels.

use std::ffi::{CString, c_char};
use std::ptr;

use pnj2k::Warning;
use pnj2k::transcode::{Layers, TranscodeParams, TranscodeReport, Transcoder};

use crate::codestream::{codestream, pnj2k_codestream};
use crate::decoder::{Spread, Threads, described, parse_options, write_warning};
use crate::encoder::hand_out;
use crate::ffi::{
    Allocator, Fail, Handle, arg, bytes, catch, guard, read_in, read_known, with, write_out,
};
use crate::types::{
    pnj2k_allocator, pnj2k_buffer, pnj2k_parse_params, pnj2k_status, pnj2k_transcode_params,
    pnj2k_transcode_report, pnj2k_warning,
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
/// The bytes its transcodes gave stay valid. NULL is ignored. It waits for
/// the threads the transcoder kept to end, as `pnj2k_pool_free` does for a
/// pool's.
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

/// Transcodes the Part 1 codestream `cs`, parsed from `data`, to an HTJ2K
/// one, or a JP2 file to a JPH file, and writes it to `out`.
///
/// Each code-block's coding passes are decoded to the quantised magnitudes
/// they give and coded again with the HT block coder (ITU-T T.814); the
/// wavelet, quantisation, tiles, precincts and progression stay as they
/// are, so the output decodes to the samples the input decodes to. A JP2
/// file gives a JPH file of the same header. A prefix of a codestream
/// gives the quality layers it holds whole; one that holds none is
/// `PNJ2K_INVALID_REQUEST`. An input that is HTJ2K already passes through
/// as it is (`PNJ2K_TRANSCODE_PASSED_THROUGH`), and so does a prefix of
/// one, whatever it holds whole.
///
/// The transcode keeps the codestream's mode. One parsed in strict mode is
/// refused, `PNJ2K_STRICT`, whatever a strict decode refuses. One parsed in
/// lenient mode is transcoded wherever a lenient decode of it succeeds,
/// whatever that decode works around: the output decodes, at every
/// resolution and every layer the transcode keeps, to the samples the
/// decode gives there. A flaw with a pixel-free repair is repaired, and the
/// output conforms; one with none is carried into the output, which a
/// strict decode then refuses. `report->repairs` says which, and the
/// transcoder keeps the decode's warnings. `data` is the data the
/// codestream was parsed from, or a longer prefix of it; the codestream's
/// limits hold, its `max_decoded_bytes` bounding what the transcode writes
/// too.
///
/// NULL `params` selects the defaults: one layer, on the caller's thread.
/// The transcoder's allocator supplies the bytes, which `pnj2k_buffer_free`
/// releases. Sets `out`'s `data`, `len`, `capacity`, `release` and
/// `release_user`, and fills `report`, which may be NULL, with what the
/// transcode did. `tr` keeps the failure's message, or the warnings of a
/// success.
///
/// The transcode runs on the caller's thread, and on others beside it where
/// `params->threads` or `params->pool` asks: to the same bytes.
///
/// `out` is checked first. If both `data` and `release` are set, it still
/// holds library-owned bytes and the call returns `PNJ2K_INVALID_ARGUMENT`.
/// Free the buffer with `pnj2k_buffer_free` before transcoding into it
/// again. Failure leaves `out` and `report` unchanged.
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
            writable(out, report)?;
            let cs = codestream(cs)?;
            transcode(t, cs, bytes(data, len)?, params, out, report)
        })
    }
}

/// Transcodes the file `data`, a Part 1 codestream or a JP2 file, to an
/// HTJ2K one or a JPH file, and writes it to `out`: a parse and
/// `pnj2k_transcode` in one call.
///
/// `parse` gives the mode and limits of the parse, which the transcode
/// keeps, NULL for lenient mode and the default limits. The rest is as
/// `pnj2k_transcode` has it. `tr` keeps the failure's message, the parse's
/// too, or the warnings of a success. A program that decodes the file as
/// well, or transcodes it more than one way, parses it once and hands the
/// codestream to `pnj2k_transcode`.
///
/// # Safety
///
/// As `pnj2k_transcode`, with `parse` NULL or pointing to a
/// `pnj2k_parse_params` whose `struct_size` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pnj2k_transcode_data(
    tr: *mut pnj2k_transcoder,
    data: *const u8,
    len: usize,
    parse: *const pnj2k_parse_params,
    params: *const pnj2k_transcode_params,
    out: *mut pnj2k_buffer,
    report: *mut pnj2k_transcode_report,
) -> pnj2k_status {
    // SAFETY: as this function's contract.
    unsafe {
        with(tr, |t| {
            writable(out, report)?;
            let data = bytes(data, len)?;
            let (mode, limits) = parse_options(parse)?;
            let options = pnj2k::ParseOptions::new().mode(mode).limits(limits);
            let cs = pnj2k::Codestream::parse(data, options)?;
            transcode(t, &cs, data, params, out, report)
        })
    }
}

/// Refuses an `out` or a `report` a transcode could not write, so that one
/// whose bytes or report have nowhere to go does no work, and one that
/// succeeds writes both.
///
/// # Safety
///
/// As `pnj2k_transcode`.
unsafe fn writable(
    out: *const pnj2k_buffer,
    report: *const pnj2k_transcode_report,
) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    let held = unsafe { read_in(out) }?;
    if held.release.is_some() && !held.data.is_null() {
        return Err(arg(
            "out holds bytes the library allocated: free them with pnj2k_buffer_free first",
        ));
    }
    if !report.is_null() {
        // SAFETY: as this function's contract.
        unsafe { read_known(report) }?;
    }
    Ok(())
}

/// Transcodes `cs`, parsed from `data`, as `params` says, into `out` and
/// `report`, which [`writable`] has passed.
///
/// # Safety
///
/// As `pnj2k_transcode`.
unsafe fn transcode(
    t: &mut pnj2k_transcoder,
    cs: &pnj2k::Codestream,
    data: &[u8],
    params: *const pnj2k_transcode_params,
    out: *mut pnj2k_buffer,
    report: *mut pnj2k_transcode_report,
) -> Result<(), Fail> {
    // SAFETY: as this function's contract.
    let (params, over) = unsafe { transcode_params(params) }?;
    if params != t.params {
        t.transcoder = Transcoder::new(params);
        t.params = params;
    }
    let mut share = None;
    let executor = t.threads.executor(over, &mut share);
    let transcoded = match executor {
        Some(on) => t
            .transcoder
            .parallel_in(on)
            .transcode_into(cs, data, &mut t.bytes),
        None => t.transcoder.transcode_into(cs, data, &mut t.bytes),
    };
    let handed = transcoded.map_err(Fail::from).and_then(|r| {
        // SAFETY: as this function's contract.
        unsafe { hand_out(&t.alloc, &t.bytes, out) }.map(|()| r)
    });
    t.bytes.clear();
    let r = handed?;
    if !report.is_null() {
        // Its size was taken by `writable`, so the write does not fail.
        // SAFETY: as this function's contract.
        unsafe { write_out(report, &report_out(&r)) }?;
    }
    // What a lenient decode of the input warns of, in its order; none for a
    // strict transcode.
    t.warnings = described(&r.warnings);
    Ok(())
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
