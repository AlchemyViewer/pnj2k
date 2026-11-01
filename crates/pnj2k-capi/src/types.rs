//! The C API's status codes, enumerations, constants and structs.
//!
//! Fields that hold an enumeration's value are `uint32_t`, so that a
//! caller's struct never holds a value Rust cannot represent; the
//! enumerations name the values.

use std::ffi::{c_char, c_void};

/// What a call did: `PNJ2K_OK`, or why it failed.
///
/// A `uint32_t` rather than an enumeration, so that a program never holds
/// a value outside an enumeration's range: the `PNJ2K_*` status constants
/// name the values, and a later version may add more, which
/// `pnj2k_status_message` describes as an unknown status.
pub type pnj2k_status = u32;

/// It succeeded.
pub const PNJ2K_OK: pnj2k_status = 0;

/// The data is neither a JPEG 2000 codestream nor a JP2 file.
pub const PNJ2K_NOT_JPEG2000: pnj2k_status = 1;

/// The data ends inside the main header, so there is nothing to decode.
pub const PNJ2K_TRUNCATED: pnj2k_status = 2;

/// A header holds a value the standard does not allow.
pub const PNJ2K_INVALID_DATA: pnj2k_status = 3;

/// The codestream needs something outside Part 1, or outside what pnj2k
/// decodes.
pub const PNJ2K_UNSUPPORTED: pnj2k_status = 4;

/// The image is larger than the limits allow.
pub const PNJ2K_LIMIT_EXCEEDED: pnj2k_status = 5;

/// The request cannot be met for this codestream: components it does not
/// have, more levels discarded than it has, a pixel format that does not
/// fit them. Or an image the encoder or a resize cannot take: no samples, a
/// side over 32768, other than 1 to 16 channels, a source buffer or stride
/// too short, a comment over 65531 bytes, a size to resize to out of range.
pub const PNJ2K_INVALID_REQUEST: pnj2k_status = 6;

/// The data handed to a call on a codestream is not the data the
/// codestream was parsed from, or a longer prefix of it: it is shorter, or
/// its first bytes, as many as were parsed, differ from them. They are
/// compared by a 64-bit digest of them all, so data that differs is taken
/// for the same only by a chance of about one in 2^64.
pub const PNJ2K_DATA_MISMATCH: pnj2k_status = 7;

/// Strict mode met something lenient mode works around.
pub const PNJ2K_STRICT: pnj2k_status = 8;

/// The cancellation token was raised.
pub const PNJ2K_CANCELLED: pnj2k_status = 9;

/// An argument is wrong: a NULL pointer, a `struct_size` this library does
/// not take, a reserved field that is not zero, a value outside its
/// enumeration, unknown flags, a stride whose rows run past any buffer, a
/// struct still holding memory the library allocated.
pub const PNJ2K_INVALID_ARGUMENT: pnj2k_status = 10;

/// An output buffer is smaller than the image, or its stride shorter than
/// a row. A source buffer that is too short is `PNJ2K_INVALID_REQUEST`.
pub const PNJ2K_BUFFER_TOO_SMALL: pnj2k_status = 11;

/// An allocator returned NULL: the caller's, or the system's for memory
/// handed to the caller or for a decode's samples and working planes.
pub const PNJ2K_OUT_OF_MEMORY: pnj2k_status = 12;

/// A bug in pnj2k: a panic, caught at the boundary. The decoder or encoder
/// it happened in has been reset and can be used again. After one inside
/// `pnj2k_codestream_extend`, the codestream keeps the headers it had
/// before, and its decodes read its packets again.
pub const PNJ2K_INTERNAL: pnj2k_status = 13;

/// An interleaved pixel format, for `pnj2k_decode_params.format` and
/// `pnj2k_image.format`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_pixel_format {
    /// In a request: the format the components suggest. One to four give
    /// grey, grey and alpha, RGB or RGBA, 16 bits per channel where any is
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
    /// Fail with `PNJ2K_STRICT` where lenient mode would report a warning.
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
    /// `tile`'s POC marker segments give more progression volumes than
    /// `pnj2k_parse_params.max_progression_volumes`; packets only later
    /// volumes give are not read.
    PNJ2K_WARNING_TOO_MANY_VOLUMES = 16,
    /// The codestream declares Profile 0 or Profile 1 but breaks one of the
    /// profile's restrictions (T.800 Table A.45), which the message names.
    PNJ2K_WARNING_PROFILE_RESTRICTION = 17,
    /// A box a JP2 file must hold is missing; `code` is its type, its four
    /// bytes as a big-endian number (0x66747970 for 'ftyp'). The file is
    /// read without it.
    PNJ2K_WARNING_MISSING_BOX = 18,
    /// The JP2 box of type `code` at `offset` is not allowed there. It is
    /// read where it lies, or ignored where it repeats one.
    PNJ2K_WARNING_MISPLACED_BOX = 19,
    /// The JP2 box of type `code` at `offset` disagrees with the
    /// codestream: an image header box whose height or width is not
    /// SIZ's, or a channel definition box that names a channel the image
    /// does not have. The codestream's size is used, and such a definition
    /// is ignored.
    PNJ2K_WARNING_INVALID_BOX = 20,
}

/// `pnj2k_decode_params.flags`: writes the last row first, as images
/// bottom-up in memory want. Not `PNJ2K_ENCODE_FLIP_ROWS`, the encode
/// flag, which a decode refuses.
pub const PNJ2K_FLIP_ROWS: u32 = 1;

/// `pnj2k_decode_params.flags`: runs the irreversible (9/7) wavelet in
/// 16-bit fixed point for components of up to 8 bits, within about a code
/// value of the default floating point.
pub const PNJ2K_FIXED_POINT: u32 = 2;

/// `pnj2k_decode_params.flags`: gives planes floating-point samples,
/// unrounded and unclamped, rather than integers.
pub const PNJ2K_FLOAT_PLANES: u32 = 4;

/// `pnj2k_decode_params.flags`: converts a JP2 file's colours to sRGB,
/// and its grey to sRGB's greyscale, as its first colour specification
/// says (sYCC, or a restricted ICC profile), upsampling as
/// `PNJ2K_UPSAMPLE` does; sRGB, greyscale and raw codestreams are left as
/// they are. `pnj2k_decode` alone takes it: with components named, or for
/// `pnj2k_decode_planes`, it is `PNJ2K_INVALID_REQUEST`.
pub const PNJ2K_SRGB: u32 = 8;

/// `pnj2k_decode_params.flags`: upsamples components subsampled on the
/// reference grid to the image's size, each pixel taking the sample at or
/// before it, so that they decode to one image; the region is then in the
/// image's pixels, and `pnj2k_decode_planes` gives every plane at the
/// image's size.
pub const PNJ2K_UPSAMPLE: u32 = 16;

/// The alignment of the memory a decoder or encoder allocates for the
/// caller (an image's pixels, a plane's samples, an encoder's codestream
/// bytes), and that it asks a caller's allocator for.
pub const PNJ2K_ALIGNMENT: usize = 16;

/// The entries of `pnj2k_reach.layers`: discarding none to 32 levels.
pub const PNJ2K_REACH_LEVELS: usize = 33;

/// Allocates `size` bytes aligned to `align`, a power of two, or returns
/// NULL. `size` is never 0. It runs on the thread of the call that
/// allocates, and must not unwind.
pub type pnj2k_alloc_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, size: usize, align: usize) -> *mut c_void>;

/// Frees memory the matching allocation function returned, given the size
/// and alignment it was asked for. `size` is never 0. It runs on whichever
/// thread frees the image, planes or buffer, and must not unwind.
pub type pnj2k_free_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, ptr: *mut c_void, size: usize, align: usize)>;

/// Where a decoder or encoder takes the memory it hands to the caller: the
/// pixels of an image a decoder allocates, the samples of planes, and an
/// encoder's codestream bytes.
///
/// Its working memory comes from the system allocator. The decoder or
/// encoder keeps a copy of the struct; its functions and `user` must work
/// for as long as the decoder or encoder, or anything it allocated, lives.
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
/// describe. All zeros are the defaults: lenient mode, at most 65535
/// samples per side, an area of 65535 times 65535, 16384 components,
/// 65535 tiles, 2^24 code-blocks per tile, decodes of up to 1 GiB, tile
/// layouts of up to 256 MiB and walks of up to 1024 progression volumes
/// per tile.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_parse_params {
    /// `sizeof(pnj2k_parse_params)`.
    pub struct_size: usize,
    /// The most samples on the reference grid, width times height; 0 for
    /// the default, 65535 times 65535.
    pub max_area: u64,
    /// The most code-blocks, and the most precincts, in one tile; 0 for the
    /// default, 2^24.
    pub max_code_blocks: u64,
    /// The most memory a decode may take for samples, in bytes; 0 for the
    /// default, 1 GiB.
    pub max_decoded_bytes: u64,
    /// A `pnj2k_mode`.
    pub mode: u32,
    /// The widest image, in samples on the reference grid; 0 for the
    /// default, 65535.
    pub max_width: u32,
    /// The tallest image; 0 for the default, 65535.
    pub max_height: u32,
    /// The most components; 0 for the default, 16384. Values over 65535
    /// count as 65535.
    pub max_components: u32,
    /// The most tiles; 0 for the default, 65535.
    pub max_tiles: u32,
    /// The most progression volumes a tile's walk through its packets takes
    /// from its POC marker segments; 0 for the default, 1024. A tile whose
    /// POC segments give more is walked through that many, and the decode
    /// warns `PNJ2K_WARNING_TOO_MANY_VOLUMES`, which strict mode fails on.
    pub max_progression_volumes: u32,
    /// The most memory the layout of code-blocks, precincts and their tag
    /// trees, with the contributions its packets add, may take, in bytes:
    /// one tile's, for a decode or a reach, and every tile's together for a
    /// codestream that `pnj2k_codestream_extend` has read; 0 for the
    /// default, 256 MiB.
    pub max_layout_bytes: u64,
}

/// What to decode, and into what. All zeros are the defaults: the whole
/// image, every component, at full resolution, in the format the components
/// suggest, top row first.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_decode_params {
    /// `sizeof(pnj2k_decode_params)`.
    pub struct_size: usize,
    /// How `pnj2k_decode` and `pnj2k_decode_planes` parse the data; NULL
    /// for the defaults. A codestream's decodes keep its own.
    pub parse: *const pnj2k_parse_params,
    /// A token that, once raised, ends the decode with `PNJ2K_CANCELLED`;
    /// NULL for none. It is checked between code-blocks and between
    /// transform levels, and must stay valid until the decode returns.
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
    /// A `pnj2k_pixel_format`; `PNJ2K_FORMAT_AUTO` for the one the
    /// components suggest.
    pub format: u32,
    /// `PNJ2K_FLIP_ROWS`, `PNJ2K_FIXED_POINT`, `PNJ2K_FLOAT_PLANES`,
    /// `PNJ2K_SRGB` and `PNJ2K_UPSAMPLE`, or'd. Any other bit, an encode
    /// flag's included, is `PNJ2K_INVALID_ARGUMENT`.
    pub flags: u32,
    /// The most quality layers to decode; 0 for all.
    pub layers: u32,
    /// The left column of the rectangle to decode, of the image as
    /// decoded after `reduce`, in the first component's samples: the
    /// pixels wherever the components are of one size, or where the
    /// decode upsamples. Tiles it misses are not read, and the output is
    /// the rectangle, clipped to the image.
    pub region_x: u32,
    /// The rectangle's top row.
    pub region_y: u32,
    /// The rectangle's width; with `region_height`, 0 for the whole image.
    pub region_width: u32,
    /// The rectangle's height; with `region_width`, 0 for the whole image.
    pub region_height: u32,
    /// The threads to spread the decode over, the caller's among them: code-
    /// blocks are decoded ahead of the transform on the others, and the
    /// output, warnings and errors are those of a decode on the caller's
    /// alone. 0 or 1 for the caller's alone. The decoder starts the threads
    /// for each decode, or with the `parallel` feature keeps a pool of as
    /// many as the last decode asked for.
    pub threads: u32,
    /// Zero.
    pub reserved: u32,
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
    /// Written zero; reserved for later fields.
    pub reserved: [u8; 3],
}

/// An image's pixels: rows of interleaved samples `stride` bytes apart.
///
/// To decode into a buffer of its own, the caller sets `pixels`, `size` and,
/// unless rows are packed, `stride`. To have the decoder allocate the
/// pixels, it leaves `pixels` NULL, and frees them with `pnj2k_image_free`,
/// which needs no decoder. An image holding pixels the decoder allocated
/// is freed before a decode or resize fills it again.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_image {
    /// `sizeof(pnj2k_image)`.
    pub struct_size: usize,
    /// The first row's first sample, aligned to 2 for a 16-bit format; NULL
    /// on input for the decoder to allocate the pixels.
    pub pixels: *mut u8,
    /// The size in bytes of the buffer at `pixels`: on input, the caller's
    /// buffer's, which a decode into it leaves; after a decode that
    /// allocated the pixels, the bytes the image takes; after
    /// `pnj2k_codestream_image_info`, the bytes a decode of the same
    /// parameters needs, for the caller to allocate. `pnj2k_image_free`
    /// never reads it: it frees `capacity` bytes.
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
    /// Must be zero, and is written zero; reserved for a later field.
    pub reserved: u32,
    /// Where the decoder allocated `pixels`, the function that frees them,
    /// which `pnj2k_image_free` calls; NULL where the pixels are the
    /// caller's. A decode or resize refuses an image whose `pixels` and
    /// `release` are both set, with `PNJ2K_INVALID_ARGUMENT`, until
    /// `pnj2k_image_free` frees them.
    pub release: pnj2k_free_fn,
    /// The value `release` takes first.
    pub release_user: *mut c_void,
    /// The library's: where the decoder allocated `pixels`, the size of the
    /// allocation, which `pnj2k_image_free` gives `release`; 0 otherwise.
    /// Only a decode and `pnj2k_image_free` write it, and the caller never
    /// does.
    pub capacity: usize,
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
    /// Written zero; reserved for a later field.
    pub reserved: u8,
    /// Complete layers for a decode that discards each number of levels.
    pub layers: [u16; PNJ2K_REACH_LEVELS],
}

/// Something a parse or decode worked around.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_warning {
    /// `sizeof(pnj2k_warning)`.
    pub struct_size: usize,
    /// A description, valid until the next parse, extend, reach, image info
    /// or decode on the decoder, or its free.
    pub message: *const c_char,
    /// The byte offset the kind describes; 0 where it has none.
    pub offset: u64,
    /// A `pnj2k_warning_kind`.
    pub kind: u32,
    /// The marker code the kind describes, 0xFF00 to 0xFFFF, or the JP2
    /// box type, its four bytes as a big-endian number; 0 where it has
    /// none.
    pub code: u32,
    /// The tile the kind describes; 0 where it has none.
    pub tile: u32,
    /// Written zero; reserved for a later field.
    pub reserved: u32,
}

/// One component's samples, at its own size, precision and signedness.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_plane {
    /// `sizeof(pnj2k_plane)`.
    pub struct_size: usize,
    /// The first row's first sample, of `sample_type`; NULL where the plane
    /// is empty. Valid until the planes are freed.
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
    /// Bits per sample.
    pub precision: u32,
    /// A `pnj2k_sample_type`.
    pub sample_type: u32,
    /// Whether samples are signed.
    pub is_signed: bool,
    /// Written zero; reserved for later fields.
    pub reserved: [u8; 7],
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
    /// 0 for binary data, 1 for ISO/IEC 8859-15 text; other values are
    /// reserved, and passed through as read.
    pub registration: u32,
    /// Written zero; reserved for a later field.
    pub reserved: u32,
}

/// One component as the SIZ marker segment describes it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_component {
    /// `sizeof(pnj2k_component)`.
    pub struct_size: usize,
    /// Bits per sample, 1 to 38.
    pub precision: u32,
    /// Horizontal subsampling: one sample every `dx` reference grid points.
    pub dx: u32,
    /// Vertical subsampling.
    pub dy: u32,
    /// Whether samples are signed.
    pub is_signed: bool,
    /// Written zero; reserved for later fields.
    pub reserved: [u8; 3],
}

/// What a texture holds, for `pnj2k_encode_params.content`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_content {
    /// Colour: base colour, emissive, any ordinary image. The first three
    /// components are coded through the colour transform.
    PNJ2K_CONTENT_COLOUR = 0,
    /// Data packed into channels: metallic and roughness, masks. No colour
    /// transform, and every component weighs the same.
    PNJ2K_CONTENT_DATA = 1,
    /// A normal map: resized with its vectors renormalised, coded as data,
    /// and losslessly with whichever colour transform gives less.
    PNJ2K_CONTENT_NORMAL = 2,
}

/// How errors are weighted when deciding what each layer holds, for
/// `pnj2k_encode_params.weighting`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_weighting {
    /// The library's default.
    PNJ2K_WEIGHTING_DEFAULT = 0,
    /// Plain squared error in the image.
    PNJ2K_WEIGHTING_OFF = 1,
    /// Colour textures' chroma weighted down.
    PNJ2K_WEIGHTING_CHROMA = 2,
    /// Luminance and chroma weighted by T.800 Annex J's contrast sensitivity
    /// weights for texels seen at `pnj2k_encode_params.pixels_per_degree`
    /// per degree.
    PNJ2K_WEIGHTING_DISTANCE = 3,
}

/// `pnj2k_encode_params.flags`: lossless, with the 5/3 wavelet and the
/// reversible colour transform, and an unbounded last layer.
///
/// The encode flags start at bit 16 and the decode flags at bit 0, so that
/// they share no bit; each call refuses the other's flags with
/// `PNJ2K_INVALID_ARGUMENT`.
pub const PNJ2K_ENCODE_REVERSIBLE: u32 = 1 << 16;

/// `pnj2k_encode_params.flags`: the image's rows run bottom to top, as
/// OpenGL's do. Not `PNJ2K_FLIP_ROWS`, the decode flag, which an encode
/// refuses.
pub const PNJ2K_ENCODE_FLIP_ROWS: u32 = 1 << 17;

/// `pnj2k_encode_params.flags`: every packet's length in the tile-part
/// header (PLT).
pub const PNJ2K_ENCODE_PACKET_LENGTHS: u32 = 1 << 18;

/// `pnj2k_encode_params.flags`: the colour of fully transparent pixels
/// filled smoothly from their neighbours before coding.
pub const PNJ2K_ENCODE_FILL_TRANSPARENT: u32 = 1 << 19;

/// `pnj2k_encode_params.flags`: no quality cap; every layer filled to its
/// size.
pub const PNJ2K_ENCODE_NO_QUALITY_CAP: u32 = 1 << 20;

/// How to encode. All zeros but `struct_size` are Second Life's upload
/// profile with the defaults: lossy colour, layers of 600 and 2000 bytes
/// and four times more up to an eighth of the raw image, no comment.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_encode_params {
    /// `sizeof(pnj2k_encode_params)`.
    pub struct_size: usize,
    /// The text of a comment (COM) marker segment, NUL-terminated UTF-8;
    /// NULL for none. It is written in ISO/IEC 8859-15 (Latin-9), as its
    /// registration says: text with a character Latin-9 does not have, or
    /// of more than 65,531 characters, is `PNJ2K_INVALID_REQUEST`, and
    /// bytes that are not UTF-8 are `PNJ2K_INVALID_ARGUMENT`.
    pub comment: *const c_char,
    /// `PNJ2K_ENCODE_REVERSIBLE`, `PNJ2K_ENCODE_FLIP_ROWS`,
    /// `PNJ2K_ENCODE_PACKET_LENGTHS`, `PNJ2K_ENCODE_FILL_TRANSPARENT` and
    /// `PNJ2K_ENCODE_NO_QUALITY_CAP`, or'd. Any other bit, a decode flag's
    /// included, is `PNJ2K_INVALID_ARGUMENT`.
    pub flags: u32,
    /// A `pnj2k_content`.
    pub content: u32,
    /// A `pnj2k_weighting`.
    pub weighting: u32,
    /// Texels per degree of view, above 0, for `PNJ2K_WEIGHTING_DISTANCE`.
    pub pixels_per_degree: f32,
    /// The size to resize the image to before coding; 0 and 0 to keep it.
    pub resize_width: u32,
    /// See `resize_width`.
    pub resize_height: u32,
    /// The last lossy layer's size as a fraction of the raw image's bytes,
    /// above 0 and at most 1, a layer as large as the raw image; 0 for an
    /// eighth. A fraction worth fewer than 600 bytes gives one lossy layer
    /// of 600 bytes. Any other value is `PNJ2K_INVALID_ARGUMENT`.
    pub rate: f32,
    /// The mean squared error per sample past which no more passes are
    /// added, in 8-bit code values, above 0; 0 for the default, so that a
    /// zeroed struct takes it. A cap of 0 would add every pass, which
    /// `PNJ2K_ENCODE_NO_QUALITY_CAP` asks for. Any other value is
    /// `PNJ2K_INVALID_ARGUMENT`. Ignored under `PNJ2K_ENCODE_NO_QUALITY_CAP`
    /// and when lossless.
    pub quality_cap: f32,
}

/// An image to encode: rows of interleaved 8-bit samples.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_source {
    /// `sizeof(pnj2k_source)`.
    pub struct_size: usize,
    /// The first row's first sample.
    pub pixels: *const u8,
    /// The buffer's size in bytes: at least `stride * (height - 1)` plus a
    /// row's bytes.
    pub size: usize,
    /// Bytes from one row to the next, at least a row's; 0 for rows packed
    /// together.
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Interleaved channels, 1 to 16.
    pub channels: u32,
    /// Must be zero; reserved for a later field.
    pub reserved: u32,
}

/// Bytes an encode made, in memory from the encoder's allocator, freed with
/// `pnj2k_buffer_free`, which needs no encoder. The caller zeroes it but
/// for `struct_size` before an encode fills it, and frees it before
/// another encode fills it again.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_buffer {
    /// `sizeof(pnj2k_buffer)`.
    pub struct_size: usize,
    /// The bytes; NULL where there are none.
    pub data: *mut u8,
    /// The number of bytes.
    pub len: usize,
    /// The library's: the size allocated, which `pnj2k_buffer_free` gives
    /// `release`.
    pub capacity: usize,
    /// The function that frees `data`, which `pnj2k_buffer_free` calls.
    pub release: pnj2k_free_fn,
    /// The value `release` takes first.
    pub release_user: *mut c_void,
}
