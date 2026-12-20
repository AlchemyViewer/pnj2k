//! OpenJPEG, linked from the installed tree that `PNJ2K_OPENJPEG_DIR` names.
//!
//! The declarations below follow `openjpeg.h` of OpenJPEG 2.5. Decodes run
//! on the calling thread alone, but for [`OpenJpeg`]'s once it is asked for
//! more threads.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::slice;

use crate::{Decoder, Error, HeapUse, JP2_SIGNATURE, Pixels};

const PATH_LEN: usize = 4096;
const CODEC_J2K: c_int = 0;
const CODEC_JP2: c_int = 2;
const STREAM_CHUNK: usize = 1 << 20;
/// `OPJ_DPARAMETERS_IGNORE_PCLR_CMAP_CDEF_FLAG`.
const IGNORE_PCLR_CMAP_CDEF: c_uint = 0x0001;

/// `opj_dparameters_t`.
#[repr(C)]
struct DParameters {
    cp_reduce: u32,
    cp_layer: u32,
    infile: [c_char; PATH_LEN],
    outfile: [c_char; PATH_LEN],
    decod_format: c_int,
    cod_format: c_int,
    da_x0: u32,
    da_x1: u32,
    da_y0: u32,
    da_y1: u32,
    m_verbose: c_int,
    tile_index: u32,
    nb_tile_to_decode: u32,
    jpwl_correct: c_int,
    jpwl_exp_comps: c_int,
    jpwl_max_tiles: c_int,
    flags: c_uint,
}

/// `opj_image_comp_t`.
#[repr(C)]
struct ImageComp {
    dx: u32,
    dy: u32,
    w: u32,
    h: u32,
    x0: u32,
    y0: u32,
    prec: u32,
    bpp: u32,
    sgnd: u32,
    resno_decoded: u32,
    factor: u32,
    data: *mut i32,
    alpha: u16,
}

/// `opj_image_t`.
#[repr(C)]
struct Image {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    numcomps: u32,
    color_space: c_int,
    comps: *mut ImageComp,
    icc_profile_buf: *mut u8,
    icc_profile_len: u32,
}

type MsgFn = unsafe extern "C" fn(*const c_char, *mut c_void);
type ReadFn = unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> usize;
type SkipFn = unsafe extern "C" fn(i64, *mut c_void) -> i64;
type SeekFn = unsafe extern "C" fn(i64, *mut c_void) -> c_int;
type FreeFn = extern "C" fn(*mut c_void);

unsafe extern "system" {
    fn opj_version() -> *const c_char;
    fn opj_set_default_decoder_parameters(parameters: *mut DParameters);
    fn opj_create_decompress(format: c_int) -> *mut c_void;
    fn opj_destroy_codec(codec: *mut c_void);
    fn opj_setup_decoder(codec: *mut c_void, parameters: *mut DParameters) -> c_int;
    fn opj_codec_set_threads(codec: *mut c_void, threads: c_int) -> c_int;
    fn opj_has_thread_support() -> c_int;
    fn opj_decoder_set_strict_mode(codec: *mut c_void, strict: c_int) -> c_int;
    fn opj_set_error_handler(codec: *mut c_void, f: Option<MsgFn>, user: *mut c_void) -> c_int;
    fn opj_set_warning_handler(codec: *mut c_void, f: Option<MsgFn>, user: *mut c_void) -> c_int;
    fn opj_set_info_handler(codec: *mut c_void, f: Option<MsgFn>, user: *mut c_void) -> c_int;
    fn opj_stream_create(buffer: usize, input: c_int) -> *mut c_void;
    fn opj_stream_destroy(stream: *mut c_void);
    fn opj_stream_set_read_function(stream: *mut c_void, f: Option<ReadFn>);
    fn opj_stream_set_skip_function(stream: *mut c_void, f: Option<SkipFn>);
    fn opj_stream_set_seek_function(stream: *mut c_void, f: Option<SeekFn>);
    fn opj_stream_set_user_data(stream: *mut c_void, data: *mut c_void, free: Option<FreeFn>);
    fn opj_stream_set_user_data_length(stream: *mut c_void, length: u64);
    fn opj_read_header(stream: *mut c_void, codec: *mut c_void, image: *mut *mut Image) -> c_int;
    fn opj_decode(codec: *mut c_void, stream: *mut c_void, image: *mut Image) -> c_int;
    fn opj_end_decompress(codec: *mut c_void, stream: *mut c_void) -> c_int;
    fn opj_image_destroy(image: *mut Image);
}

/// The C heap calls OpenJPEG has made since the process began.
///
/// `None` where they cannot be counted. They can on Windows with the MSVC
/// runtime, where OpenJPEG's calls resolve to this crate's counting
/// forwarders, and without the `mimalloc` feature, which those forwarders
/// do not link beside.
#[must_use]
pub fn heap_use() -> Option<HeapUse> {
    #[cfg(all(target_env = "msvc", not(feature = "mimalloc")))]
    return Some(crate::crt_heap::usage());
    #[cfg(not(all(target_env = "msvc", not(feature = "mimalloc"))))]
    return None;
}

/// The linked library's version string.
#[must_use]
pub fn version() -> String {
    // SAFETY: opj_version returns a pointer to a static NUL-terminated string.
    unsafe { CStr::from_ptr(opj_version()) }
        .to_string_lossy()
        .into_owned()
}

unsafe extern "C" {
    fn pnj2k_oracle_opj_encode(
        px: *const u8,
        w: c_int,
        h: c_int,
        comps: c_int,
        reversible: c_int,
        layer_bytes: *const c_uint,
        layers: c_int,
        weighted: c_int,
        out: *mut *mut u8,
        out_len: *mut usize,
    ) -> c_int;
    fn pnj2k_oracle_opj_free(data: *mut u8);
}

/// Encodes an image as an OpenJPEG-based Second Life viewer uploads it.
///
/// The image is `comps` interleaved 8-bit channels, `width` by `height`,
/// rows top to bottom. The viewer's settings are one tile, LRCP, the
/// colour transform on three or more
/// components, quality layers ending at `layer_bytes` (0 for an unbounded
/// last layer), and fewer levels where a side is too short for OpenJPEG to
/// take five. `weighted` sets the viewer's component weights 1, 0.3, 0.3
/// and 1 through its patched OpenJPEG for lossy encodes with at least three
/// components. Weights have no effect on other encodes. An upstream OpenJPEG
/// installation returns an error when an encode needs the weighting hook.
///
/// # Errors
///
/// OpenJPEG refused the image or the parameters, or weighted lossy colour
/// was requested from a library without the viewer's weighting hook.
pub fn encode(
    px: &[u8],
    width: u32,
    height: u32,
    comps: u8,
    reversible: bool,
    layer_bytes: &[u32],
    weighted: bool,
) -> Result<Vec<u8>, Error> {
    let need = width as usize * height as usize * usize::from(comps);
    if px.len() < need || layer_bytes.is_empty() {
        return Err(Error::new("encode: short buffer or no layers"));
    }
    let mut out = ptr::null_mut();
    let mut len = 0usize;
    // SAFETY: px holds width x height x comps samples, layer_bytes holds
    // `layers` entries, and out and len are written by the shim on success.
    let status = unsafe {
        pnj2k_oracle_opj_encode(
            px.as_ptr(),
            width as c_int,
            height as c_int,
            c_int::from(comps),
            c_int::from(reversible),
            layer_bytes.as_ptr(),
            layer_bytes.len() as c_int,
            c_int::from(weighted),
            &raw mut out,
            &raw mut len,
        )
    };
    if status == 2 {
        return Err(Error::new(
            "OpenJPEG component weighting requires a viewer-patched library",
        ));
    }
    if status != 0 || out.is_null() {
        return Err(Error::new("OpenJPEG could not encode the image"));
    }
    // SAFETY: on success the shim gives `len` bytes at `out`, which it
    // allocated and which pnj2k_oracle_opj_free releases.
    let bytes = unsafe { slice::from_raw_parts(out, len) }.to_vec();
    // SAFETY: as above; released once.
    unsafe { pnj2k_oracle_opj_free(out) };
    Ok(bytes)
}

#[cfg(test)]
mod encode_tests {
    use super::*;

    #[test]
    fn unweighted_lossless_encode_round_trips() {
        let pixels: Vec<u8> = (0..16 * 16 * 3).map(|i| (i * 37) as u8).collect();
        let bytes = encode(&pixels, 16, 16, 3, true, &[0], false).unwrap();
        let planes = decode_planes(&bytes, 0, 0).unwrap();
        assert_eq!(planes.len(), 3);
        for (channel, plane) in planes.iter().enumerate() {
            let expected: Vec<i32> = pixels
                .iter()
                .skip(channel)
                .step_by(3)
                .map(|&v| i32::from(v))
                .collect();
            assert_eq!(plane.samples, expected);
        }
    }

    #[test]
    fn a_decode_over_threads_gives_the_pixels_of_one() {
        let pixels: Vec<u8> = (0..128 * 128 * 3).map(|i| (i * 37) as u8).collect();
        let bytes = encode(&pixels, 128, 128, 3, true, &[0], false).unwrap();
        let mut decoder = OpenJpeg::default();
        let one = decoder.decode(&bytes, 0).unwrap();
        assert_eq!(one.data, pixels);
        // A library built with no thread support decodes on one alone.
        if decoder.set_threads(4) {
            assert_eq!(decoder.decode(&bytes, 0).unwrap(), one);
        }
        assert!(decoder.set_threads(1));
        assert_eq!(decoder.decode(&bytes, 0).unwrap(), one);
    }

    #[test]
    fn weighted_encode_requires_the_installed_hook() {
        let pixels = vec![128u8; 16 * 16 * 3];
        let encoded = encode(&pixels, 16, 16, 3, false, &[200], true);
        if cfg!(openjpeg_component_weights) {
            let bytes = encoded.unwrap();
            assert_eq!(decode_planes(&bytes, 0, 0).unwrap().len(), 3);
        } else {
            assert_eq!(
                encoded.unwrap_err().0,
                "OpenJPEG component weighting requires a viewer-patched library"
            );
        }
    }

    #[test]
    fn weights_remain_a_noop_for_reversible_or_fewer_than_three_components() {
        for (reversible, components) in [(true, 3u8), (false, 1), (false, 2)] {
            let pixels = vec![128u8; 16 * 16 * usize::from(components)];
            let encode_with = |weighted| {
                encode(&pixels, 16, 16, components, reversible, &[200], weighted).unwrap()
            };
            assert_eq!(encode_with(true), encode_with(false));
        }
    }
}

/// A component as OpenJPEG decodes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plane {
    /// Width in samples, at the resolution decoded.
    pub width: u32,
    /// Height in rows, at the resolution decoded.
    pub height: u32,
    /// Horizontal subsampling.
    pub dx: u32,
    /// Vertical subsampling.
    pub dy: u32,
    /// Precision in bits.
    pub precision: u32,
    /// Whether the samples are signed.
    pub signed: bool,
    /// `width * height` samples, row after row.
    pub samples: Vec<i32>,
}

/// Decodes `data` with `reduce` resolution levels discarded and at most
/// `layers` quality layers (0 for all) into OpenJPEG's component planes.
///
/// # Errors
///
/// Whatever OpenJPEG reports.
pub fn decode_planes(data: &[u8], reduce: u32, layers: u32) -> Result<Vec<Plane>, Error> {
    decode_with(data, reduce, layers, true, 0, 0, planes)
}

/// Decodes `data` into the codestream's components.
///
/// As [`decode_planes`] does, with `reduce` resolution levels discarded,
/// but leaving a JP2 file's palette, component mapping and channel
/// definitions unapplied; and with OpenJPEG's strict mode off where
/// `strict` is false, so that a truncated codestream decodes to what its
/// whole packets hold.
///
/// # Errors
///
/// Whatever OpenJPEG reports.
pub fn decode_components(data: &[u8], reduce: u32, strict: bool) -> Result<Vec<Plane>, Error> {
    decode_with(data, reduce, 0, strict, IGNORE_PCLR_CMAP_CDEF, 0, planes)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "what `decode_with` takes, beside functions that can fail"
)]
fn planes(comps: &[ImageComp]) -> Result<Vec<Plane>, Error> {
    Ok(comps
        .iter()
        .map(|c| Plane {
            width: c.w,
            height: c.h,
            dx: c.dx,
            dy: c.dy,
            precision: c.prec,
            signed: c.sgnd != 0,
            samples: samples(c).to_vec(),
        })
        .collect())
}

/// OpenJPEG as a [`Decoder`], decoding every layer.
///
/// Asked for more than one thread, it gives each decode's codec a pool of
/// that many, as `opj_decompress -threads` does; the calling thread hands
/// the pool its jobs and waits for them.
#[derive(Debug, Default)]
pub struct OpenJpeg {
    /// What `opj_codec_set_threads` is given: 0 for the calling thread
    /// alone.
    threads: c_int,
}

impl Decoder for OpenJpeg {
    fn name(&self) -> &'static str {
        "OpenJPEG"
    }

    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error> {
        decode_with(
            data,
            u32::from(reduce),
            0,
            true,
            0,
            self.threads,
            interleave,
        )
    }

    fn set_threads(&mut self, threads: usize) -> bool {
        self.threads = 0;
        if threads == 1 {
            return true;
        }
        // SAFETY: opj_has_thread_support takes nothing and reads how the
        // library was built.
        let threaded = unsafe { opj_has_thread_support() } != 0;
        match c_int::try_from(threads) {
            Ok(n) if threaded && n > 1 => {
                self.threads = n;
                true
            }
            _ => false,
        }
    }
}

/// Decodes `data` as a viewer built on OpenJPEG decodes a texture's prefix:
/// with strict mode off, so that a truncated tile-part decodes to what its
/// whole packets hold.
///
/// # Errors
///
/// Whatever OpenJPEG reports.
pub fn decode_lenient(data: &[u8], reduce: u8) -> Result<Pixels, Error> {
    decode_with(data, u32::from(reduce), 0, false, 0, 0, interleave)
}

/// Interleaves equally sized components into 8-bit samples, level shifting
/// signed ones and scaling other precisions to 8 bits.
fn interleave(comps: &[ImageComp]) -> Result<Pixels, Error> {
    let first = comps.first().ok_or_else(|| Error::new("no components"))?;
    let (width, height) = (first.w, first.h);
    if comps.iter().any(|c| (c.w, c.h) != (width, height)) {
        return Err(Error::new("components differ in size"));
    }
    let channels = comps.len();
    let mut data = vec![0u8; width as usize * height as usize * channels];
    for (k, comp) in comps.iter().enumerate() {
        let prec = comp.prec.clamp(1, 31) as i32;
        let offset = if comp.sgnd != 0 { 1 << (prec - 1) } else { 0 };
        let shift = prec - 8;
        for (i, &v) in samples(comp).iter().enumerate() {
            let v = v.saturating_add(offset);
            let v = if shift >= 0 { v >> shift } else { v << -shift };
            data[i * channels + k] = v.clamp(0, 255) as u8;
        }
    }
    Ok(Pixels {
        width,
        height,
        channels: channels as u32,
        data,
    })
}

fn samples(comp: &ImageComp) -> &[i32] {
    if comp.data.is_null() {
        return &[];
    }
    // SAFETY: OpenJPEG gives a decoded component `w * h` samples at `data`,
    // which live as long as the image the component belongs to.
    unsafe { slice::from_raw_parts(comp.data, comp.w as usize * comp.h as usize) }
}

struct Codec(*mut c_void);

impl Drop for Codec {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the codec came from opj_create_decompress and is
            // destroyed once, here.
            unsafe { opj_destroy_codec(self.0) }
        }
    }
}

struct Stream(*mut c_void);

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the stream came from opj_stream_create and is destroyed
            // once, here.
            unsafe { opj_stream_destroy(self.0) }
        }
    }
}

struct OwnedImage(*mut Image);

impl Drop for OwnedImage {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the image came from opj_read_header and is destroyed
            // once, here.
            unsafe { opj_image_destroy(self.0) }
        }
    }
}

/// The bytes a stream reads, and how far it has read.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

/// Reads up to `n` bytes into `buffer`.
///
/// # Safety
///
/// `user` points to the [`Reader`] registered with the stream, which no
/// other call is using, and `buffer` to at least `n` writable bytes.
unsafe extern "C" fn read(buffer: *mut c_void, n: usize, user: *mut c_void) -> usize {
    // SAFETY: `user` is the Reader that decode_with registered, which
    // outlives the stream, and OpenJPEG calls back on one thread.
    let reader = unsafe { &mut *user.cast::<Reader<'_>>() };
    let left = reader.data.len() - reader.pos;
    if left == 0 {
        return usize::MAX;
    }
    let count = n.min(left);
    // SAFETY: OpenJPEG hands a buffer of at least `n` bytes, and `count`
    // bytes from `pos` lie inside the data.
    unsafe {
        ptr::copy_nonoverlapping(reader.data.as_ptr().add(reader.pos), buffer.cast(), count);
    };
    reader.pos += count;
    count
}

/// Moves `n` bytes on, or back.
///
/// # Safety
///
/// `user` points to the [`Reader`] registered with the stream, which no
/// other call is using.
unsafe extern "C" fn skip(n: i64, user: *mut c_void) -> i64 {
    // SAFETY: as in `read`.
    let reader = unsafe { &mut *user.cast::<Reader<'_>>() };
    let len = reader.data.len() as i64;
    let pos = reader.pos as i64;
    if n > 0 && pos == len {
        return -1;
    }
    let next = pos.saturating_add(n).clamp(0, len);
    reader.pos = next as usize;
    next - pos
}

/// Moves to byte `n`.
///
/// # Safety
///
/// `user` points to the [`Reader`] registered with the stream, which no
/// other call is using.
unsafe extern "C" fn seek(n: i64, user: *mut c_void) -> c_int {
    // SAFETY: as in `read`.
    let reader = unsafe { &mut *user.cast::<Reader<'_>>() };
    if n < 0 || n as u64 > reader.data.len() as u64 {
        return 0;
    }
    reader.pos = n as usize;
    1
}

/// Keeps a message OpenJPEG gives.
///
/// # Safety
///
/// `message` is NULL or a NUL-terminated string, and `user` NULL or the
/// list of messages registered with the codec, which no other call is
/// using.
unsafe extern "C" fn collect(message: *const c_char, user: *mut c_void) {
    if message.is_null() || user.is_null() {
        return;
    }
    // SAFETY: OpenJPEG passes a NUL-terminated message, and `user` is the
    // message list decode_with registered, which outlives the codec.
    let (message, list) = unsafe { (CStr::from_ptr(message), &mut *user.cast::<Vec<String>>()) };
    list.push(message.to_string_lossy().trim_end().to_owned());
}

extern "C" fn ignore(_: *const c_char, _: *mut c_void) {}

fn failure(step: &str, messages: &[String]) -> Error {
    if messages.is_empty() {
        Error::new(format!("OpenJPEG: {step} failed"))
    } else {
        Error::new(format!("OpenJPEG: {step} failed: {}", messages.join("; ")))
    }
}

/// Decodes `data` with the decoder parameters' `flags`, on a pool of
/// `threads` threads or, for 0, the calling thread alone, and hands the
/// decoded components to `take`, all within the lifetime of OpenJPEG's
/// image.
fn decode_with<T>(
    data: &[u8],
    reduce: u32,
    layers: u32,
    strict: bool,
    flags: c_uint,
    threads: c_int,
    take: impl FnOnce(&[ImageComp]) -> Result<T, Error>,
) -> Result<T, Error> {
    // Declared first so that they are dropped last, after the codec and the
    // stream that point at them.
    let mut messages: Vec<String> = Vec::new();
    let mut reader = Reader { data, pos: 0 };

    let format = if data.starts_with(JP2_SIGNATURE) {
        CODEC_JP2
    } else {
        CODEC_J2K
    };
    // SAFETY: opj_create_decompress returns a codec the guard owns, or null.
    let codec = Codec(unsafe { opj_create_decompress(format) });
    if codec.0.is_null() {
        return Err(Error::new("OpenJPEG: no decoder"));
    }
    let user = (&raw mut messages).cast::<c_void>();
    // SAFETY: the codec is live and `messages` outlives it.
    unsafe {
        opj_set_error_handler(codec.0, Some(collect), user);
        opj_set_warning_handler(codec.0, Some(ignore), ptr::null_mut());
        opj_set_info_handler(codec.0, Some(ignore), ptr::null_mut())
    };

    let mut parameters = MaybeUninit::<DParameters>::uninit();
    // SAFETY: opj_set_default_decoder_parameters writes every field.
    let mut parameters = unsafe {
        opj_set_default_decoder_parameters(parameters.as_mut_ptr());
        parameters.assume_init()
    };
    parameters.cp_reduce = reduce;
    parameters.cp_layer = layers;
    parameters.flags |= flags;
    // SAFETY: the codec is live and the parameters are valid for the call.
    if unsafe { opj_setup_decoder(codec.0, &raw mut parameters) } == 0 {
        return Err(failure("setup", &messages));
    }
    // SAFETY: the codec is live and set up, and no header is read yet.
    unsafe { opj_codec_set_threads(codec.0, threads) };
    if !strict {
        // SAFETY: as above.
        unsafe { opj_decoder_set_strict_mode(codec.0, 0) };
    }

    // SAFETY: opj_stream_create returns a stream the guard owns, or null.
    let stream = Stream(unsafe { opj_stream_create(STREAM_CHUNK, 1) });
    if stream.0.is_null() {
        return Err(Error::new("OpenJPEG: no stream"));
    }
    // SAFETY: the stream is live and `reader` outlives it; the reader lives
    // on this stack, so the stream is given no function to free it.
    unsafe {
        opj_stream_set_user_data(stream.0, (&raw mut reader).cast(), None);
        opj_stream_set_user_data_length(stream.0, data.len() as u64);
        opj_stream_set_read_function(stream.0, Some(read));
        opj_stream_set_skip_function(stream.0, Some(skip));
        opj_stream_set_seek_function(stream.0, Some(seek));
    };

    let mut image = OwnedImage(ptr::null_mut());
    // SAFETY: the codec and stream are live; the image pointer, once set,
    // belongs to the guard.
    if unsafe { opj_read_header(stream.0, codec.0, &raw mut image.0) } == 0 || image.0.is_null() {
        return Err(failure("header", &messages));
    }
    // SAFETY: the codec, stream and image are live.
    if unsafe { opj_decode(codec.0, stream.0, image.0) } == 0 {
        return Err(failure("decode", &messages));
    }
    // SAFETY: the codec and stream are live.
    if unsafe { opj_end_decompress(codec.0, stream.0) } == 0 {
        return Err(failure("end", &messages));
    }
    // SAFETY: NULL, or an image live until its guard drops, after `take`
    // returns.
    let Some(image) = (unsafe { image.0.as_ref() }) else {
        return Err(Error::new("OpenJPEG: no image"));
    };
    let comps = if image.comps.is_null() {
        &[][..]
    } else {
        // SAFETY: OpenJPEG gives `numcomps` components at `comps`.
        unsafe { slice::from_raw_parts(image.comps, image.numcomps as usize) }
    };
    if comps.iter().any(|c| c.data.is_null()) {
        return Err(Error::new("OpenJPEG: a component was not decoded"));
    }
    take(comps)
}
