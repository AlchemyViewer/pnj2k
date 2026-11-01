//! The C API's status codes, enumerations, constants and structs.
//!
//! Fields that hold an enumeration's value are `uint32_t`, so that a
//! caller's struct never holds a value Rust cannot represent; the
//! enumerations name the values.

use std::ffi::{c_char, c_void};

/// What a call did.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_status {
    /// It succeeded.
    PNJ2K_OK = 0,
    /// The data is neither a JPEG 2000 codestream nor a JP2 file.
    PNJ2K_NOT_JPEG2000 = 1,
    /// The data ends inside the main header, so there is nothing to decode.
    PNJ2K_TRUNCATED = 2,
    /// A header holds a value the standard does not allow.
    PNJ2K_INVALID_DATA = 3,
    /// The codestream needs something outside Part 1, or outside what
    /// pnj2k decodes.
    PNJ2K_UNSUPPORTED = 4,
    /// The image is larger than the limits allow.
    PNJ2K_LIMIT_EXCEEDED = 5,
    /// The request cannot be met for this codestream: components it does
    /// not have, more levels discarded than it has, a pixel format that does
    /// not fit them.
    PNJ2K_INVALID_REQUEST = 6,
    /// The data is not the data the codestream was parsed from, or a longer
    /// prefix of it.
    PNJ2K_DATA_MISMATCH = 7,
    /// Strict mode met something lenient mode works around.
    PNJ2K_STRICT = 8,
    /// The cancellation token was raised.
    PNJ2K_CANCELLED = 9,
    /// An argument is wrong: a NULL pointer, a `struct_size` this library
    /// does not take, a value outside its enumeration, unknown flags.
    PNJ2K_INVALID_ARGUMENT = 10,
    /// The caller's buffer is smaller than the image, or its stride shorter
    /// than a row.
    PNJ2K_BUFFER_TOO_SMALL = 11,
    /// The caller's allocator returned NULL.
    PNJ2K_OUT_OF_MEMORY = 12,
    /// A bug in pnj2k: a panic, caught at the boundary. The decoder it
    /// happened in has been reset and can be used again.
    PNJ2K_INTERNAL = 13,
}

/// An interleaved pixel format, for `pnj2k_decode_params.format` and
/// `pnj2k_image.format`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_pixel_format {
    /// In a request: the format the components suggest. One to four give
    /// grey, grey and alpha, RGB or RGBA, 16 bits a channel where any is
    /// deeper than 8.
    PNJ2K_FORMAT_AUTO = 0,
    /// One 8-bit channel.
    PNJ2K_FORMAT_GRAY8 = 1,
    /// Two 8-bit channels.
    PNJ2K_FORMAT_GRAY_ALPHA8 = 2,
    /// Three 8-bit channels.
    PNJ2K_FORMAT_RGB8 = 3,
    /// Four 8-bit channels.
    PNJ2K_FORMAT_RGBA8 = 4,
    /// One 16-bit channel, in native byte order.
    PNJ2K_FORMAT_GRAY16 = 5,
    /// Two 16-bit channels.
    PNJ2K_FORMAT_GRAY_ALPHA16 = 6,
    /// Three 16-bit channels.
    PNJ2K_FORMAT_RGB16 = 7,
    /// Four 16-bit channels.
    PNJ2K_FORMAT_RGBA16 = 8,
}

/// How a parse and its decodes treat input that departs from the standard,
/// for `pnj2k_parse_params.mode`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_mode {
    /// Decode every conforming codestream, and also work around damage and
    /// truncation where the data allows, reporting each as a warning.
    PNJ2K_MODE_LENIENT = 0,
    /// Fail with `PNJ2K_STRICT` where lenient mode would
    /// report a warning.
    PNJ2K_MODE_STRICT = 1,
}

/// The order packets follow through a tile, for `pnj2k_info.progression`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_progression {
    /// Layer, resolution, component, position.
    PNJ2K_PROGRESSION_LRCP = 0,
    /// Resolution, layer, component, position.
    PNJ2K_PROGRESSION_RLCP = 1,
    /// Resolution, position, component, layer.
    PNJ2K_PROGRESSION_RPCL = 2,
    /// Position, component, resolution, layer.
    PNJ2K_PROGRESSION_PCRL = 3,
    /// Component, position, resolution, layer.
    PNJ2K_PROGRESSION_CPRL = 4,
}

/// The type of a plane's samples, for `pnj2k_plane.sample_type`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_sample_type {
    /// `int32_t`: integer samples of components up to 31 bits.
    PNJ2K_SAMPLES_I32 = 0,
    /// `int64_t`: integer samples of deeper components.
    PNJ2K_SAMPLES_I64 = 1,
    /// `float`: unrounded, unclamped samples of components up to 16 bits,
    /// where the request asked for `PNJ2K_FLOAT_PLANES`.
    PNJ2K_SAMPLES_F32 = 2,
    /// `double`: unrounded, unclamped samples of deeper components.
    PNJ2K_SAMPLES_F64 = 3,
}

/// What a parse or decode worked around, for `pnj2k_warning.kind`.
///
/// Offsets count bytes from the start of the data, a JP2 file's boxes
/// included.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_warning_kind {
    /// A kind this header does not know; the message describes it.
    PNJ2K_WARNING_OTHER = 0,
    /// The data ends before the codestream does. A prefix of a file decodes
    /// to what its whole packets give.
    PNJ2K_WARNING_TRUNCATED = 1,
    /// Bytes follow the EOC marker, at `offset`. They are ignored.
    PNJ2K_WARNING_TRAILING_DATA = 2,
    /// The tile-part at `offset` claims more bytes than the data holds.
    PNJ2K_WARNING_LENGTH_PAST_END = 3,
    /// The tile-part at `offset` has a length that does not end on a
    /// marker; it runs to the next one.
    PNJ2K_WARNING_LENGTH_MISMATCH = 4,
    /// A marker segment the decoder does not know, `code` at `offset`, was
    /// skipped.
    PNJ2K_WARNING_UNKNOWN_MARKER = 5,
    /// The marker segment `code` at `offset` runs past the end of its
    /// header or of the data.
    PNJ2K_WARNING_SEGMENT_OVERRUN = 6,
    /// The main header marker segment `code` at `offset` has a length that
    /// does not end on a marker.
    PNJ2K_WARNING_BAD_SEGMENT_LENGTH = 7,
    /// The marker `code` at `offset` is not allowed there, and is ignored.
    PNJ2K_WARNING_MISPLACED_MARKER = 8,
    /// The tile-part at `offset` names a tile the image does not have.
    PNJ2K_WARNING_BAD_TILE_INDEX = 9,
    /// A damaged packet header in `tile`; the rest of its tile-part is not
    /// read.
    PNJ2K_WARNING_BAD_PACKET_HEADER = 10,
    /// An EPH marker the coding style promises is missing in `tile`.
    PNJ2K_WARNING_MISSING_EPH = 11,
    /// A code-block's data in `tile` holds a marker; its data ends there.
    PNJ2K_WARNING_MARKER_IN_CODE_BLOCK = 12,
    /// A code-block in `tile` has more coding passes than its bit-planes
    /// allow.
    PNJ2K_WARNING_TOO_MANY_PASSES = 13,
    /// A segmentation symbol in `tile` decoded wrong, so a code-block's data
    /// is damaged.
    PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL = 14,
    /// The colour transform could not be applied to `tile`.
    PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED = 15,
}

/// `pnj2k_decode_params.flags`: writes the last row first, as images
/// bottom-up in memory want.
pub const PNJ2K_FLIP_ROWS: u32 = 1;

/// `pnj2k_decode_params.flags`: runs the irreversible (9/7) wavelet in
/// 16-bit fixed point for components of up to 8 bits, within about a code
/// value of the default floating point.
pub const PNJ2K_FIXED_POINT: u32 = 2;

/// `pnj2k_decode_params.flags`: gives planes floating-point samples,
/// unrounded and unclamped, rather than integers.
pub const PNJ2K_FLOAT_PLANES: u32 = 4;

/// The alignment of the memory a decoder allocates for the caller, and that
/// it asks a caller's allocator for.
pub const PNJ2K_ALIGNMENT: usize = 16;

/// The entries of `pnj2k_reach.layers`: discarding none to 32 levels.
pub const PNJ2K_REACH_LEVELS: usize = 33;

/// Allocates `size` bytes aligned to `align`, a power of two, or returns
/// NULL.
pub type pnj2k_alloc_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, size: usize, align: usize) -> *mut c_void>;

/// Frees memory the matching allocation function returned, given the size
/// and alignment it was asked for.
pub type pnj2k_free_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, ptr: *mut c_void, size: usize, align: usize)>;

/// Where a decoder takes the memory it hands to the caller: the pixels of
/// an image it allocates and the samples of planes.
///
/// Its working memory comes from the system allocator.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_allocator {
    /// `sizeof(pnj2k_allocator)`.
    pub struct_size: usize,
    /// Allocates; must not be NULL.
    pub allocate: pnj2k_alloc_fn,
    /// Frees; must not be NULL.
    pub deallocate: pnj2k_free_fn,
    /// Passed to both.
    pub user: *mut c_void,
}

/// How to parse a codestream: its mode and the largest image it may
/// describe. All zeros are the defaults: lenient, and any image up to 65535
/// samples a side with decodes of up to 1 GiB.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_parse_params {
    /// `sizeof(pnj2k_parse_params)`.
    pub struct_size: usize,
    /// The most samples on the reference grid, width times height; 0 for
    /// the default.
    pub max_area: u64,
    /// The most code-blocks, and the most precincts, in one tile; 0 for the
    /// default.
    pub max_code_blocks: u64,
    /// The most memory a decode may take for samples, in bytes; 0 for the
    /// default.
    pub max_decoded_bytes: u64,
    /// A `pnj2k_mode`.
    pub mode: u32,
    /// The widest image, in samples on the reference grid; 0 for the
    /// default.
    pub max_width: u32,
    /// The tallest image; 0 for the default.
    pub max_height: u32,
    /// The most components; 0 for the default.
    pub max_components: u32,
    /// The most tiles; 0 for the default.
    pub max_tiles: u32,
}

/// What to decode, and into what. All zeros are the defaults: the whole
/// image, every component, at full resolution, in the format the components
/// suggest, top row first.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_decode_params {
    /// `sizeof(pnj2k_decode_params)`.
    pub struct_size: usize,
    /// How `pnj2k_decode` and
    /// `pnj2k_decode_planes` parse the data;
    /// NULL for the defaults. A codestream's decodes keep its own.
    pub parse: *const pnj2k_parse_params,
    /// A token that, once raised, ends the decode with
    /// `PNJ2K_CANCELLED`; NULL for none. It is checked
    /// between code-blocks and between transform levels.
    pub cancel: *const crate::pnj2k_cancel,
    /// Resolution levels to discard: each side is halved that many times,
    /// rounding up.
    pub reduce: u32,
    /// The first component to decode.
    pub first_component: u32,
    /// How many components to decode; 0 for every one from
    /// `first_component`. Components a colour transform joins to them are
    /// decoded as well, but not output.
    pub component_count: u32,
    /// A `pnj2k_pixel_format`; `PNJ2K_FORMAT_AUTO`
    /// for the one the components suggest.
    pub format: u32,
    /// `PNJ2K_FLIP_ROWS`, `PNJ2K_FIXED_POINT` and
    /// `PNJ2K_FLOAT_PLANES`, or'd.
    pub flags: u32,
    /// The most quality layers to decode; 0 for all.
    pub layers: u32,
}

/// What a codestream's main header says.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct pnj2k_info {
    /// `sizeof(pnj2k_info)`.
    pub struct_size: usize,
    /// Image width: the reference grid's width less the image offset.
    pub width: u32,
    /// Image height.
    pub height: u32,
    /// Horizontal offset of the image on the reference grid.
    pub x_offset: u32,
    /// Vertical offset of the image on the reference grid.
    pub y_offset: u32,
    /// Number of components.
    pub components: u32,
    /// The largest component precision, in bits.
    pub precision: u32,
    /// Nominal tile width.
    pub tile_width: u32,
    /// Nominal tile height.
    pub tile_height: u32,
    /// Number of tiles.
    pub tiles: u32,
    /// Decomposition levels in the main header's coding style. Tiles and
    /// components may override it.
    pub levels: u32,
    /// The most levels a decode can discard: from a parsed codestream, the
    /// fewest any tile-component has; from a probe, which reads only the
    /// main header's coding style, `levels`.
    pub max_reduce: u32,
    /// Quality layers.
    pub layers: u32,
    /// A `pnj2k_progression`: the main header's progression order.
    pub progression: u32,
    /// Nominal code-block width.
    pub code_block_width: u32,
    /// Nominal code-block height.
    pub code_block_height: u32,
    /// The capabilities field (Rsiz): 0 for unrestricted Part 1, 1 and 2 for
    /// Profiles 0 and 1, other values for later profiles.
    pub profile: u32,
    /// Whether any component is signed.
    pub is_signed: bool,
    /// Whether any component is subsampled.
    pub subsampled: bool,
    /// Whether the main header's wavelet is the reversible 5/3.
    pub reversible: bool,
    /// Whether the main header asks for a colour transform on the first
    /// three components.
    pub colour_transform: bool,
    /// Whether the data is a JP2 file rather than a raw codestream.
    pub jp2: bool,
}

/// An image's pixels: rows of interleaved samples `stride` bytes apart.
///
/// To decode into a buffer of its own, the caller sets `pixels`, `size` and,
/// unless rows are packed, `stride`. To have the decoder allocate the
/// pixels, it leaves `pixels` NULL, and frees them with
/// `pnj2k_image_free`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_image {
    /// `sizeof(pnj2k_image)`.
    pub struct_size: usize,
    /// The first row's first sample, aligned to 2 for a 16-bit format; NULL
    /// on input for the decoder to allocate the pixels.
    pub pixels: *mut u8,
    /// The buffer's size in bytes. After a decode it allocated, the size it
    /// allocated; after `pnj2k_codestream_image_info`, the size a decode needs.
    pub size: usize,
    /// Bytes from one row to the next, even for a 16-bit format; 0 on input
    /// for rows packed together.
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The `pnj2k_pixel_format` written.
    pub format: u32,
    /// Where the decoder allocated `pixels`, the function that frees them,
    /// which `pnj2k_image_free` calls; NULL
    /// otherwise.
    pub release: pnj2k_free_fn,
    /// The value `release` takes first.
    pub release_user: *mut c_void,
}

/// How much of a codestream some data holds: for each number of discarded
/// levels, the quality layers whose packets are wholly present for the
/// resolutions such a decode needs.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_reach {
    /// `sizeof(pnj2k_reach)`.
    pub struct_size: usize,
    /// How many entries of `layers` mean anything: a decode can discard
    /// fewer levels than this.
    pub levels: u32,
    /// Whether every packet of every tile was wholly present.
    pub complete: bool,
    /// Complete layers for a decode that discards each number of levels.
    pub layers: [u16; PNJ2K_REACH_LEVELS],
}

/// Something a parse or decode worked around.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_warning {
    /// `sizeof(pnj2k_warning)`.
    pub struct_size: usize,
    /// A description, valid until the next call that takes the decoder.
    pub message: *const c_char,
    /// The byte offset the kind describes; 0 where it has none.
    pub offset: u64,
    /// A `pnj2k_warning_kind`.
    pub kind: u32,
    /// The marker code the kind describes, 0xFF00 to 0xFFFF; 0 where it has
    /// none.
    pub code: u32,
    /// The tile the kind describes; 0 where it has none.
    pub tile: u32,
}

/// One component's samples, at its own size, precision and signedness.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_plane {
    /// `sizeof(pnj2k_plane)`.
    pub struct_size: usize,
    /// The first row's first sample, of `sample_type`;
    /// NULL where the plane is empty. Valid until the planes are freed.
    pub samples: *const c_void,
    /// Bytes from one row to the next.
    pub stride: usize,
    /// Width in samples.
    pub width: u32,
    /// Height in samples.
    pub height: u32,
    /// Where the plane starts on the component's own grid, at the
    /// resolution decoded.
    pub x0: u32,
    /// Where the plane starts vertically.
    pub y0: u32,
    /// Bits a sample.
    pub precision: u32,
    /// A `pnj2k_sample_type`.
    pub sample_type: u32,
    /// Whether samples are signed.
    pub is_signed: bool,
}

/// A comment (COM) marker segment.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_comment {
    /// `sizeof(pnj2k_comment)`.
    pub struct_size: usize,
    /// The comment's bytes, valid until the codestream is extended or
    /// freed; not terminated.
    pub data: *const u8,
    /// The number of bytes.
    pub len: usize,
    /// 0 for binary data, 1 for ISO/IEC 8859-15 text.
    pub registration: u32,
}

/// One component as the SIZ marker segment describes it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_component {
    /// `sizeof(pnj2k_component)`.
    pub struct_size: usize,
    /// Bits a sample, 1 to 38.
    pub precision: u32,
    /// Horizontal subsampling: one sample every `dx` reference grid points.
    pub dx: u32,
    /// Vertical subsampling.
    pub dy: u32,
    /// Whether samples are signed.
    pub is_signed: bool,
}
