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

/// The data ends before the main header does, so there is nothing to decode.
pub const PNJ2K_TRUNCATED: pnj2k_status = 2;

/// A header holds a value the standard does not allow.
pub const PNJ2K_INVALID_DATA: pnj2k_status = 3;

/// The codestream needs something outside Part 1, or outside what pnj2k
/// decodes or transcodes.
pub const PNJ2K_UNSUPPORTED: pnj2k_status = 4;

/// The image is larger than the limits allow.
///
/// Or the pixels or planes the decoder would allocate for the caller are
/// more bytes than `max_decoded_bytes`: pixels in rows the stride asked
/// for apart, or planes copied into the caller's allocator's memory while
/// the planes decoded are still held. Nothing is asked of the allocator.
///
/// Or an encode's parameters ask more of it than its image allows: packets,
/// or its tiles' resolutions and subbands, past four for each of its
/// samples and 2^20 more; steps of ordering the tiles' packets, one for
/// each progression change and each resolution of each tile, past 16 a
/// sample and 2^24 more; tile layouts of code-blocks, precincts and tag
/// trees, with what its threads reserve, past 16 bytes a sample and 64 MiB
/// more; the code-blocks and packets its layers' allocation sizes past 16 a
/// sample and 2^24 more, which may be found only once the image is coded;
/// or a region of interest's rectangles, over the tile-components it
/// applies to, past as many. Or its coded data is past the 4 GiB a
/// tile-part holds.
pub const PNJ2K_LIMIT_EXCEEDED: pnj2k_status = 5;

/// The request cannot be met for this codestream or image.
///
/// For a codestream: components it does not have, more levels discarded
/// than it has, a pixel format that does not fit them. For an encode:
/// parameters outside Part 1's limits or that do not fit the image, the
/// message naming which, a comment over 65531 bytes and a size to resize
/// to out of range, or of more pixels than 64 times the image's and 2048
/// by 2048 together, among them. Or a transcode the transcoder cannot make:
/// of a prefix that holds no quality layer whole, or to a magnitude bound
/// outside 8 to 74.
pub const PNJ2K_INVALID_REQUEST: pnj2k_status = 6;

/// The data is not the data the codestream was parsed from.
///
/// The data handed to a call on a codestream must be that data or a longer
/// prefix of it: this data is shorter, or its first bytes, as many as were
/// parsed, differ from them. They are compared by a 64-bit digest of them
/// all, so data that differs is taken for the same only by a chance of
/// about one in 2^64.
pub const PNJ2K_DATA_MISMATCH: pnj2k_status = 7;

/// Strict mode met something lenient mode works around.
pub const PNJ2K_STRICT: pnj2k_status = 8;

/// The cancellation token was raised.
pub const PNJ2K_CANCELLED: pnj2k_status = 9;

/// An argument is wrong.
///
/// A NULL pointer, a `struct_size` this library does not take, a reserved
/// field that is not zero, a value outside its enumeration, unknown flags,
/// a stride whose rows run past any buffer, a struct still holding memory
/// the library allocated.
pub const PNJ2K_INVALID_ARGUMENT: pnj2k_status = 10;

/// An output buffer is smaller than the image, or its stride shorter than a
/// row.
///
/// A source buffer that is too short is `PNJ2K_INVALID_IMAGE`.
pub const PNJ2K_BUFFER_TOO_SMALL: pnj2k_status = 11;

/// An allocator returned NULL.
///
/// It was the caller's, or the system's for memory handed to the caller, for
/// a decode's samples, working planes and tile layouts, or for an encode's or
/// a resize's working memory.
pub const PNJ2K_OUT_OF_MEMORY: pnj2k_status = 12;

/// A bug in pnj2k: a panic, caught at the boundary.
///
/// The decoder, encoder or transcoder it happened in has been reset and
/// can be used again. After one inside
/// `pnj2k_codestream_extend` or `pnj2k_stream_update`, the codestream keeps
/// the headers it had before, and its decodes read its packets again.
pub const PNJ2K_INTERNAL: pnj2k_status = 13;

/// What was handed in to encode or resize does not make an image.
///
/// It has no samples, a side over 32768 or other than 1 to 16 channels; its
/// buffer or stride is too short for its rows; its components do not fit
/// it; or a sample lies outside its precision. The message says which.
pub const PNJ2K_INVALID_IMAGE: pnj2k_status = 14;

/// An interleaved pixel format, for `pnj2k_decode_params.format` and
/// `pnj2k_image.format`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_pixel_format {
    /// In a request: the format the components suggest.
    ///
    /// One to four give grey, grey and alpha, RGB or RGBA, 16 bits per
    /// channel where any is deeper than 8.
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
    /// Decode every conforming codestream, and work around damage and
    /// truncation.
    ///
    /// A workaround is made where the data allows, and each is reported as a
    /// warning.
    PNJ2K_MODE_LENIENT = 0,
    /// Fail with `PNJ2K_STRICT` where lenient mode would report a warning.
    PNJ2K_MODE_STRICT = 1,
}

/// How far the parse of a stream's file has come, which
/// `pnj2k_stream_get_state` gives.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_stream_state {
    /// The main header has not come whole, so there is nothing to decode.
    PNJ2K_STREAM_WAITING = 0,
    /// The main header has come, and nothing after it.
    ///
    /// The codestream is the one `pnj2k_codestream_parse_main_header` gives:
    /// it decodes to mid-grey, at the image's size and in its pixel format.
    /// More of the main header may follow. Strict mode never gives it.
    PNJ2K_STREAM_HEADER_ONLY = 1,
    /// The main header has ended, as `pnj2k_codestream_parse` needs it to.
    ///
    /// The codestream decodes to what the data holds of the image.
    PNJ2K_STREAM_PARSED = 2,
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

/// The type of a component's samples, for `pnj2k_plane.sample_type` and
/// `pnj2k_component_source.sample_type`.
///
/// A type has one value in both, so a decoded plane's integer samples are
/// encoded again by copying its fields.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_sample_type {
    /// `uint8_t`: source samples of unsigned components of up to 8 bits.
    ///
    /// No decode gives it.
    PNJ2K_SAMPLES_U8 = 0,
    /// `uint16_t`: source samples of unsigned components of up to 16 bits.
    ///
    /// No decode gives it.
    PNJ2K_SAMPLES_U16 = 1,
    /// `int32_t`: a decode's integer samples of components up to 31 bits,
    /// and source samples of components of up to 32 bits, signed or not.
    PNJ2K_SAMPLES_I32 = 2,
    /// `int64_t`: a decode's integer samples of deeper components, and
    /// source samples of any component.
    PNJ2K_SAMPLES_I64 = 3,
    /// `float`: unrounded, unclamped samples of components up to 16 bits.
    ///
    /// Given where the request asked for `PNJ2K_FLOAT_PLANES`. No encode
    /// takes it.
    PNJ2K_SAMPLES_F32 = 4,
    /// `double`: unrounded, unclamped samples of deeper components, given
    /// as `float` is.
    PNJ2K_SAMPLES_F64 = 5,
}

/// What a parse or decode worked around, for `pnj2k_warning.kind`.
///
/// Offsets count bytes from the start of the data, a JP2 file's boxes
/// included.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_warning_kind {
    /// A kind this library has no value for; the message describes it.
    ///
    /// A library newer than the header may give a value past the last the
    /// header names: a program reads it as this.
    PNJ2K_WARNING_OTHER = 0,
    /// The data ends before the codestream does.
    ///
    /// A prefix of a file decodes to what its whole packets give.
    PNJ2K_WARNING_TRUNCATED = 1,
    /// Bytes follow the EOC marker, at `offset`. They are ignored.
    PNJ2K_WARNING_TRAILING_DATA = 2,
    /// The tile-part at `offset` claims more bytes than the data holds.
    PNJ2K_WARNING_LENGTH_PAST_END = 3,
    /// The tile-part at `offset` has a length that does not end on a marker.
    ///
    /// It runs to the next one.
    PNJ2K_WARNING_LENGTH_MISMATCH = 4,
    /// A marker segment the decoder does not know, `code` at `offset`, was
    /// skipped.
    PNJ2K_WARNING_UNKNOWN_MARKER = 5,
    /// The marker segment `code` at `offset` runs past its header or the
    /// data.
    PNJ2K_WARNING_SEGMENT_OVERRUN = 6,
    /// The marker segment `code` at `offset` has a wrong length.
    ///
    /// The length does not end on a marker, counts bytes past the segment's
    /// last field, or is below the least the segment can have.
    PNJ2K_WARNING_BAD_SEGMENT_LENGTH = 7,
    /// The marker `code` at `offset` is not allowed there.
    ///
    /// It is skipped, with any segment it begins, and an SOT or EOC marker
    /// in a tile-part header ends the header, the tile-part having no
    /// packet data. But a CAP, PRF or CPF marker segment out of its place
    /// in the main header, and a tile's first POC marker segment in a
    /// tile-part header other than its first tile-part's, are read all the
    /// same. Strict mode alone also reports a PPT or POC marker segment in
    /// a tile-part header later than the packets it gives headers or a
    /// progression to, which lenient mode reads with no warning.
    PNJ2K_WARNING_MISPLACED_MARKER = 8,
    /// The tile-part at `offset` names a tile the image does not have.
    PNJ2K_WARNING_BAD_TILE_INDEX = 9,
    /// A damaged packet header in `tile`; the rest of its tile-part is not
    /// read.
    PNJ2K_WARNING_BAD_PACKET_HEADER = 10,
    /// An EPH marker the coding style promises is missing in `tile`.
    PNJ2K_WARNING_MISSING_EPH = 11,
    /// A code-block's data in `tile` holds a marker; data of Part 1's
    /// passes ends there, and an HT code-block's segment is read whole.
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
    /// `pnj2k_parse_params.max_progression_volumes`.
    ///
    /// Packets only later volumes give are not read.
    PNJ2K_WARNING_TOO_MANY_VOLUMES = 16,
    /// The codestream breaks a restriction of the profile it declares (T.800
    /// Table A.45).
    ///
    /// It declares Profile 0 or Profile 1, and the message names the
    /// restriction.
    PNJ2K_WARNING_PROFILE_RESTRICTION = 17,
    /// A box a JP2 file must hold is missing.
    ///
    /// `code` is its type, its four bytes as a big-endian number (0x66747970
    /// for 'ftyp'). The file is read without it.
    PNJ2K_WARNING_MISSING_BOX = 18,
    /// The JP2 box of type `code` at `offset` is not allowed there.
    ///
    /// It is read where it lies, or ignored where it repeats one.
    PNJ2K_WARNING_MISPLACED_BOX = 19,
    /// The JP2 box of type `code` at `offset` disagrees with the codestream.
    ///
    /// It is an image header box whose height, width, component count or
    /// bits per component is not SIZ's, or whose length, compression type,
    /// UnkC or IPR T.800 I.5.3.1 does not allow; a bits per component box
    /// whose bits are not SIZ's, or of components all alike (I.5.3.2); a
    /// component mapping box with a reserved mapping type, read
    /// as direct use, or that names a component or palette column the file
    /// does not have, which a decode into pixels refuses with
    /// `PNJ2K_INVALID_DATA`, or in a header box with no palette box, which
    /// is ignored; or a channel definition box that names a channel
    /// the image does not have, leaves one out, gives a colour no channel, or
    /// gives two channels one type and association or a colour two opacity
    /// channels (I.5.3.6), or makes a channel of
    /// signed values opacity (T.800 Table I.16); or a colour
    /// specification box of sRGB, greyscale or sYCC over a colour channel of
    /// signed values, which none of them takes (T.800 Table I.10). Strict
    /// mode also holds the first colour specification box to a method and
    /// enumerated space the file's format defines, the file type box to
    /// its brand, a JPH file's codestream to HTJ2K, channel definitions
    /// and component mappings to T.800 Tables I.14 to I.19, and boxes to
    /// Annex I's structure; the message names the rule. The codestream's
    /// size is used, and a definition of a channel the image lacks is
    /// ignored.
    PNJ2K_WARNING_INVALID_BOX = 20,
    /// The colour transform joins components of different bit depths in
    /// `tile`.
    ///
    /// T.800 does not allow that; it is applied all the same.
    PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH = 21,
    /// The marker segment `code` at `offset` holds a value the standard
    /// does not allow.
    ///
    /// In a tile-part header, the header ends there, and the tile-part has
    /// no packet data. A POC marker segment whose bounds T.800 Table A.32
    /// does not allow gives the packets its bounds cover, if any.
    PNJ2K_WARNING_INVALID_SEGMENT = 22,
    /// The PPM or PPT marker segment `code` at `offset` does not end with a
    /// completed packet header (T.800 A.7.4, A.7.5).
    ///
    /// The header is read across the segment's end all the same.
    PNJ2K_WARNING_PACKED_HEADER_SPLIT = 23,
    /// A second marker segment `code`, at `offset`, in a header that allows
    /// one.
    ///
    /// A second COD or QCD, a second COC, QCC or RGN for one component, a
    /// repeated TLM, PLT, PPM or PPT index, or a main header's second CRG,
    /// PRF or CPF. The later COD, QCD, COC, QCC or RGN takes precedence; the
    /// first CRG, PRF or CPF stands.
    PNJ2K_WARNING_DUPLICATE_SEGMENT = 24,
    /// The codestream holds no tile-part, though T.800 A.4.2 requires one.
    ///
    /// Every tile is missing.
    PNJ2K_WARNING_NO_TILE_PARTS = 25,
    /// The tile-part at `offset` is out of order, or miscounts its tile's
    /// tile-parts.
    ///
    /// Its index (TPsot) is not the number of its tile's tile-parts before
    /// it, or its count of them (TNsot) is neither 0 nor how many the
    /// codestream holds. Its packet data is read in the order the codestream
    /// holds it.
    PNJ2K_WARNING_TILE_PART_ORDER = 26,
    /// An HT code-block's data in `tile` is not as T.814 clause 7 has it.
    ///
    /// Data T.814 gives no meaning decodes to zero coefficients; data that
    /// breaks a rule but stays decodable is decoded all the same.
    PNJ2K_WARNING_BAD_HT_CODE_BLOCK = 27,
    /// The codestream has HT code-blocks but does not declare itself an
    /// HTJ2K one, in SIZ's Rsiz and a CAP marker segment (T.814 A.2, A.3).
    ///
    /// They are decoded as HT code-blocks all the same.
    PNJ2K_WARNING_HT_NOT_DECLARED = 28,
    /// The HTJ2K codestream breaks a restriction of T.814 Annex A.
    ///
    /// The message names the restriction. It is decoded all the same.
    PNJ2K_WARNING_HT_RESTRICTION = 29,
    /// `tile`'s packets follow RPCL or PCRL over a component whose samples
    /// are not a power of two apart (T.800 B.12.1.3, B.12.1.4).
    ///
    /// They are read in the order B.12's loops give all the same.
    PNJ2K_WARNING_PROGRESSION_SAMPLING = 30,
    /// A code-block's data in `tile` does not end as T.800 has it end.
    ///
    /// A raw segment of selective arithmetic coding bypass ends with 0xFF,
    /// which D.6 forbids; or, which a strict decode alone looks for, a
    /// segment under predictable termination ends otherwise than D.4.2 or
    /// D.6 has it end, or a packet gives a code-block bytes that end with
    /// 0xFF, which B.10.7 forbids. A lenient decode decodes a raw
    /// segment's passes as they would be without its last 0xFF.
    PNJ2K_WARNING_BAD_TERMINATION = 31,
    /// A tile-part's packet data holds bytes, from `offset`, that no packet
    /// of its tile takes (T.800 B.11).
    ///
    /// They are ignored.
    PNJ2K_WARNING_TRAILING_PACKET_DATA = 32,
    /// A whole codestream holds tile-parts, but none of `tile`, though
    /// T.800 B.11 has each tile hold one.
    ///
    /// The tile is missing. A prefix, which a longer one may complete, is
    /// not warned of.
    PNJ2K_WARNING_MISSING_TILE = 33,
    /// A code-block in `tile`, under a region-of-interest shift larger
    /// than its sub-band's Mb, gives a coefficient of the background a bit
    /// at or above 2^Mb, which no conforming encoder writes (T.800 E-2).
    ///
    /// The coefficient keeps its Mb lowest bit-planes, as T.800 H.1 has it.
    PNJ2K_WARNING_BACKGROUND_PAST_MB = 34,
}

/// `pnj2k_decode_params.flags`: writes the last row first, as images
/// bottom-up in memory want. A decode into planes refuses it.
///
/// Not `PNJ2K_ENCODE_FLIP_ROWS`, the encode flag, which a decode refuses.
pub const PNJ2K_FLIP_ROWS: u32 = 1;

/// `pnj2k_decode_params.flags`: runs the irreversible (9/7) wavelet in 32-bit
/// floating point.
///
/// It applies to components of up to 8 bits.
///
/// A decode runs it in 16-bit fixed point for them by default, which is
/// faster and, for an image that decodes within its components' range,
/// within about a code value of floating point; data that decodes far
/// outside it, as truncated or damaged data may, can saturate fixed point.
/// These run in floating point either way:
///
/// - a component whose packets the decode reads hold data fine enough for
///   fixed point's own rounding to count, a quantisation error of under
///   about two code values RMS: most finely quantised whole files, and a
///   prefix or a decode of fewer layers where what it reads is that fine
///   (docs/behaviour.md, "Fixed or floating point");
/// - an image's alpha, the second component of two or the fourth of four,
///   so that its 0 and 255 stay 0 and 255;
/// - a component the decode synthesises no level of, its lowest resolution
///   alone, where `reduce` discards all its levels;
/// - every component of an image of 32 by 32 pixels or fewer at the
///   resolution decoded (a region of a larger image keeps fixed point);
/// - planes of `PNJ2K_FLOAT_PLANES`.
///
/// Fixed point is so left to coarse data, a texture's first bytes among
/// them. Floating point decodes the third and fourth no slower, and fixed
/// point put up to three of their samples in a hundred a code value from
/// it.
pub const PNJ2K_FLOATING_POINT: u32 = 2;

/// `pnj2k_decode_params.flags`: gives planes floating-point samples,
/// unrounded and unclamped, rather than integers. A decode into pixels
/// refuses it.
pub const PNJ2K_FLOAT_PLANES: u32 = 4;

/// `pnj2k_decode_params.flags`: converts a JP2 file's colours to sRGB.
///
/// Colours go to sRGB, and grey to sRGB's greyscale, as the file's first
/// colour specification says (sYCC, or a restricted ICC profile without
/// lookup tables for rendering intent 0); sRGB, greyscale and raw
/// codestreams are left as they are. Subsampled components are upsampled
/// to T.800 I.5.3.1.1's default image size: the reference grid divided by
/// the greatest common divisor of every component's subsampling, which is
/// the grid itself wherever a component is not subsampled. With
/// `PNJ2K_UPSAMPLE` too, they are upsampled to the grid. `pnj2k_decode` alone takes it: with
/// components named, or for `pnj2k_decode_planes`, it is
/// `PNJ2K_INVALID_REQUEST`.
pub const PNJ2K_SRGB: u32 = 8;

/// `pnj2k_decode_params.flags`: upsamples subsampled components.
///
/// Components subsampled on the reference grid are brought to the image's
/// size, each pixel taking the sample at or before it, or, with
/// `PNJ2K_INTERPOLATE`, a blend of the samples about it, so that they
/// decode to one image; the region is then in the image's pixels, and
/// `pnj2k_decode_planes` gives every plane at the image's size.
pub const PNJ2K_UPSAMPLE: u32 = 16;

/// `pnj2k_decode_params.flags`: interpolates between a subsampled component's
/// samples, rather than repeating them.
///
/// It applies where `PNJ2K_UPSAMPLE` or `PNJ2K_SRGB` upsamples the component.
///
/// A sample lies on the reference grid at its index times the
/// subsampling, moved by the component's registration offset (CRG)
/// against the first component's. A pixel on a sample takes it, and one
/// between samples is interpolated linearly from the four about it:
/// integers exactly, rounded once to the nearest and a half upwards. Past a
/// component's first or last sample, that sample stands. A component a
/// JP2 file's palette looks up holds indices, which blended would name a
/// third entry, and is repeated, unless the request names components,
/// which turns the palette off. The picture is the smoother, at no more
/// time than repeating takes. The reference image
/// ITU-T T.803 Annex G compares a subsampled file with repeats samples,
/// so a decode held to its limits leaves this out. Without `PNJ2K_UPSAMPLE`
/// or `PNJ2K_SRGB` it does nothing.
pub const PNJ2K_INTERPOLATE: u32 = 32;

/// The alignment of the memory a decoder, encoder or transcoder allocates
/// for the caller.
///
/// That memory is an image's pixels, a plane's samples and an encoder's or
/// a transcoder's codestream bytes. It is also the alignment asked of a
/// caller's allocator.
pub const PNJ2K_ALIGNMENT: usize = 16;

/// The entries of `pnj2k_reach.layers`: discarding none to 32 levels.
pub const PNJ2K_REACH_LEVELS: usize = 33;

/// Allocates `size` bytes aligned to `align`, a power of two, or returns NULL.
///
/// `size` is never 0. Memory off `align` is given back to the matching
/// free function, and the call that asked for it fails with
/// `PNJ2K_INVALID_ARGUMENT`. It runs on the thread of the call that
/// allocates, and must not unwind. It must not call a pnj2k function on the
/// decoder, encoder or transcoder whose call it runs in.
pub type pnj2k_alloc_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, size: usize, align: usize) -> *mut c_void>;

/// Frees memory the matching allocation function returned.
///
/// It is given the size and alignment the allocation was asked for. `size`
/// is never 0. It runs on whichever thread frees the image, planes or
/// buffer, and must not unwind. It must not call a pnj2k function on the
/// decoder, encoder, transcoder or planes whose call it runs in.
pub type pnj2k_free_fn =
    Option<unsafe extern "C" fn(user: *mut c_void, ptr: *mut c_void, size: usize, align: usize)>;

/// Where a decoder, encoder or transcoder takes the memory it hands to the
/// caller.
///
/// That memory is the pixels of an image a decoder allocates, the samples of
/// planes, and an encoder's or a transcoder's codestream bytes.
///
/// Its working memory comes from the system allocator. The decoder, encoder
/// or transcoder keeps a copy of the struct; its functions and `user` must
/// work for as long as it, or anything it allocated, lives.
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

/// How to parse a codestream: its mode and the largest image allowed.
///
/// All zeros are the defaults: lenient mode, at most 65535
/// samples per side, an area of 65535 times 65535, 16384 components,
/// 65535 tiles, 2^24 code-blocks per tile, decodes of up to 1 GiB, tile
/// layouts of up to 256 MiB and walks of up to 2387055 progression volumes
/// per tile, the most a conforming codestream gives a tile.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_parse_params {
    /// `sizeof(pnj2k_parse_params)`.
    pub struct_size: usize,
    /// The most samples on the reference grid, width times height.
    ///
    /// 0 for the default, 65535 times 65535.
    pub max_area: u64,
    /// The most code-blocks, and the most precincts, in one tile; 0 for the
    /// default, 2^24.
    pub max_code_blocks: u64,
    /// The most memory a decode may take for samples, in bytes.
    ///
    /// 0 for the default, 1 GiB.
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
    /// The most progression volumes a tile's packet walk takes from its POC
    /// marker segments.
    ///
    /// 0 for the default, 2387055: a full POC segment of 9361 volumes in
    /// each of the 255 tile-part headers a tile can have, the most a
    /// conforming codestream gives a tile. A tile whose POC segments give
    /// more is walked through that many, and the decode warns
    /// `PNJ2K_WARNING_TOO_MANY_VOLUMES`, which strict mode fails on.
    pub max_progression_volumes: u32,
    /// The most memory the layout of code-blocks and precincts may take, in
    /// bytes.
    ///
    /// The layout holds the code-blocks, the precincts and their tag trees,
    /// with the contributions its packets add. The limit is on one tile's,
    /// for a decode or a reach, and on every tile's together for a codestream
    /// that `pnj2k_codestream_extend` has read. 0 for the default, 256 MiB.
    pub max_layout_bytes: u64,
}

/// What to decode, and into what.
///
/// All zeros are the defaults: the whole image, every component, at full
/// resolution, in the format the components suggest, top row first.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_decode_params {
    /// `sizeof(pnj2k_decode_params)`.
    pub struct_size: usize,
    /// How `pnj2k_decode` and `pnj2k_decode_planes` parse the data; NULL for
    /// the defaults.
    ///
    /// A codestream's decodes keep its own.
    pub parse: *const pnj2k_parse_params,
    /// A token that, once raised, ends the decode with `PNJ2K_CANCELLED`;
    /// NULL for none.
    ///
    /// It is checked between code-blocks and between transform levels, and
    /// must stay valid until the decode returns.
    pub cancel: *const crate::pnj2k_cancel,
    /// Resolution levels to discard: each side is halved that many times,
    /// rounding up.
    pub reduce: u32,
    /// The first component to decode.
    pub first_component: u32,
    /// How many components to decode; 0 for every one from `first_component`.
    ///
    /// Components a colour transform joins to them are decoded as well, but
    /// not output.
    pub component_count: u32,
    /// A `pnj2k_pixel_format`; `PNJ2K_FORMAT_AUTO` for the one the
    /// components suggest. `PNJ2K_FORMAT_RGBA8` takes one to three
    /// channels as well as four: grey is put into red, green and blue, and
    /// alpha is 255 where there is none, as the decode packs the pixels.
    /// A decode into planes takes `PNJ2K_FORMAT_AUTO` alone.
    pub format: u32,
    /// `PNJ2K_FLIP_ROWS`, `PNJ2K_FLOATING_POINT`, `PNJ2K_FLOAT_PLANES`,
    /// `PNJ2K_SRGB`, `PNJ2K_UPSAMPLE` and `PNJ2K_INTERPOLATE`, or'd.
    ///
    /// Any other bit, an encode flag's included, is `PNJ2K_INVALID_ARGUMENT`.
    pub flags: u32,
    /// The most quality layers to decode; 0 for all.
    ///
    /// Not as Rust's `DecodeRequest::layers`, where 0 decodes none.
    pub layers: u32,
    /// The left column of the rectangle to decode.
    ///
    /// The rectangle is of the image as decoded after `reduce`, in the first
    /// component's samples: the pixels wherever the components are of one
    /// size, or where the decode upsamples. Tiles it misses are not read, and
    /// the output is the rectangle, clipped to the image.
    pub region_x: u32,
    /// The rectangle's top row.
    pub region_y: u32,
    /// The rectangle's width; with `region_height`, 0 for the whole image.
    pub region_width: u32,
    /// The rectangle's height; with `region_width`, 0 for the whole image.
    pub region_height: u32,
    /// Number of decode threads, including the caller.
    ///
    /// Other threads decode blocks ahead of the transform. Output, warnings
    /// and errors match a decode on the caller alone: a decode whose
    /// threads' working memory would take it past the parse's
    /// `max_decoded_bytes` runs on fewer threads, down to the caller's
    /// alone, rather than fail.
    ///
    /// 0 or 1 uses only the caller. The count is capped at the machine's
    /// available parallelism. Threads start for each decode unless the
    /// `parallel` feature is enabled, which retains a pool sized for the
    /// last decode.
    ///
    /// With `pool` set it is the most of the pool's threads the decode
    /// spreads over, and 0 is every one of them.
    pub threads: u32,
    /// Zero.
    pub reserved: u32,
    /// A pool from `pnj2k_pool_new` whose threads the decode spreads over,
    /// shared with every other decode given it; NULL for the decoder's own
    /// threads. It must stay valid until the decode returns.
    pub pool: *const crate::pnj2k_pool,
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
    /// The most levels a decode can discard.
    ///
    /// From a parsed codestream it is the fewest any tile-component has; from
    /// a probe, which reads only the main header's coding style, it is
    /// `levels`.
    pub max_reduce: u32,
    /// Quality layers.
    pub layers: u32,
    /// A `pnj2k_progression`: the main header's progression order.
    pub progression: u32,
    /// Nominal code-block width.
    pub code_block_width: u32,
    /// Nominal code-block height.
    pub code_block_height: u32,
    /// The capabilities field (Rsiz).
    ///
    /// It is 0 for unrestricted Part 1, 1 and 2 for Profiles 0 and 1, and
    /// other values for later profiles.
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
    /// Whether the main header's coding style has HT code-blocks: the
    /// codestream is an HTJ2K one. Tiles and components may override it.
    pub ht: bool,
    /// Written zero; reserved for later fields.
    pub reserved: [u8; 2],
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
    /// The first row's first sample, aligned to 2 for a 16-bit format.
    ///
    /// NULL on input for the decoder to allocate the pixels.
    pub pixels: *mut u8,
    /// Buffer size in bytes.
    ///
    /// Caller-owned buffers keep their supplied size after decoding. For
    /// decoder-allocated pixels, this is the image's byte count. After
    /// `pnj2k_codestream_image_info`, it is the size needed to decode with
    /// the same parameters. `pnj2k_image_free` frees `capacity` bytes and
    /// does not read this field.
    pub size: usize,
    /// Bytes from one row to the next, even for a 16-bit format.
    ///
    /// 0 on input for rows packed together. A decode and
    /// `pnj2k_codestream_image_info` write the stride they used, which the
    /// next call given the struct takes for the stride asked for: zero it,
    /// or set your own, before a call whose rows may be longer, or that
    /// call gives `PNJ2K_BUFFER_TOO_SMALL`. `pnj2k_image_free` clears it
    /// with the pixels it frees.
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The `pnj2k_pixel_format` written.
    pub format: u32,
    /// Must be zero, and is written zero; reserved for a later field.
    pub reserved: u32,
    /// The function that frees `pixels`, where the decoder allocated them.
    ///
    /// `pnj2k_image_free` calls it; NULL where the pixels are the caller's. A
    /// decode or resize refuses an image whose `pixels` and `release` are
    /// both set, with `PNJ2K_INVALID_ARGUMENT`, until `pnj2k_image_free`
    /// frees them.
    pub release: pnj2k_free_fn,
    /// The value `release` takes first.
    pub release_user: *mut c_void,
    /// The library's: the size of the allocation, where the decoder allocated
    /// `pixels`.
    ///
    /// `pnj2k_image_free` gives it to `release`; 0 otherwise. Only a decode
    /// and `pnj2k_image_free` write it, and the caller never does.
    pub capacity: usize,
}

/// How much of a codestream some data holds.
///
/// For each number of discarded levels, it gives the quality layers whose
/// packets are wholly present for the resolutions such a decode needs.
///
/// A decode that discards levels reads a tile's packets only as far as the
/// last of the resolutions it keeps, and its reach counts for its own
/// number of discards and more alone, from `first`. `pnj2k_codestream_reach`
/// reads every packet.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_reach {
    /// `sizeof(pnj2k_reach)`.
    pub struct_size: usize,
    /// One past the last entry of `layers` that means anything: a decode
    /// can discard fewer levels than this.
    pub levels: u32,
    /// Whether every packet of every tile was read and wholly present: not
    /// for a decode that discards levels where a packet comes after the
    /// last of the resolutions it keeps.
    pub complete: bool,
    /// The first entry of `layers` that means anything: the levels the
    /// decode discarded, or 0 from `pnj2k_codestream_reach`. Those before
    /// it are 0.
    pub first: u8,
    /// Complete layers for a decode that discards each number of levels.
    pub layers: [u16; PNJ2K_REACH_LEVELS],
}

/// Something a parse or decode worked around.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_warning {
    /// `sizeof(pnj2k_warning)`.
    pub struct_size: usize,
    /// A description of the warning.
    ///
    /// It is valid until the next parse, extend, reach, layer ends, image
    /// info or decode on the decoder, or its free.
    pub message: *const c_char,
    /// The byte offset the kind describes; 0 where it has none.
    pub offset: u64,
    /// A `pnj2k_warning_kind`.
    pub kind: u32,
    /// The marker code or JP2 box type the kind describes; 0 where it has
    /// none.
    ///
    /// A marker code is 0xFF00 to 0xFFFF, and a box type is its four bytes as
    /// a big-endian number.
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
    /// is empty.
    ///
    /// Valid until the planes are freed.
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
    /// The comment's bytes, valid until the codestream is extended, parsed
    /// again or freed; not terminated.
    pub data: *const u8,
    /// The number of bytes.
    pub len: usize,
    /// 0 for binary data, 1 for ISO/IEC 8859-15 text.
    ///
    /// Other values are reserved, and passed through as read.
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
    /// Colour: base colour, emissive, any ordinary image.
    ///
    /// The first three components are coded through the colour transform.
    PNJ2K_CONTENT_COLOUR = 0,
    /// Data packed into channels: metallic and roughness, masks.
    ///
    /// No colour transform, and every component weighs the same.
    PNJ2K_CONTENT_DATA = 1,
    /// A normal map: resized with its vectors renormalised, and coded as
    /// data.
    ///
    /// Losslessly, it is coded with whichever colour transform gives less.
    PNJ2K_CONTENT_NORMAL = 2,
}

/// How errors are weighted when deciding what each layer holds, for
/// `pnj2k_encode_params.weighting`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_weighting {
    /// The preset's: none for Part 1's, and for Second Life's upload
    /// profile `PNJ2K_WEIGHTING_DISTANCE` for texels seen close up.
    ///
    /// The profile applies whichever weighting is set at half strength,
    /// each weight's square root, and counts alpha's error one and a half
    /// times colour's; Part 1's applies it whole and counts them alike.
    PNJ2K_WEIGHTING_DEFAULT = 0,
    /// Plain squared error in the image.
    PNJ2K_WEIGHTING_OFF = 1,
    /// Colour textures' chroma weighted down.
    PNJ2K_WEIGHTING_CHROMA = 2,
    /// Luminance and chroma weighted by T.800 Annex J's contrast sensitivity
    /// weights.
    ///
    /// The weights are for texels seen at
    /// `pnj2k_encode_params.pixels_per_degree` per degree.
    PNJ2K_WEIGHTING_DISTANCE = 3,
}

/// `pnj2k_encode_params.flags`: lossless, with the 5/3 wavelet and the
/// reversible colour transform.
///
/// The last layer is unbounded.
///
/// The encode flags start at bit 16 and the decode flags at bit 0, so that
/// they share no bit; each call refuses the other's flags with
/// `PNJ2K_INVALID_ARGUMENT`.
pub const PNJ2K_ENCODE_REVERSIBLE: u32 = 0x1_0000;

/// `pnj2k_encode_params.flags`: the image's rows run bottom to top, as
/// OpenGL's do.
///
/// Not `PNJ2K_FLIP_ROWS`, the decode flag, which an encode refuses.
pub const PNJ2K_ENCODE_FLIP_ROWS: u32 = 0x2_0000;

/// `pnj2k_encode_params.flags`: every packet's length in the tile-part
/// header (PLT).
pub const PNJ2K_ENCODE_PACKET_LENGTHS: u32 = 0x4_0000;

/// `pnj2k_encode_params.flags`: the colour of fully transparent pixels
/// filled smoothly from their neighbours before coding.
pub const PNJ2K_ENCODE_FILL_TRANSPARENT: u32 = 0x8_0000;

/// How to encode.
///
/// All zeros but `struct_size` are Part 1's defaults
/// (`PNJ2K_PRESET_PART1`): one tile, five levels of the 9/7 wavelet, the
/// colour transform where three colour components allow it, one layer of
/// every pass, a raw codestream. `preset` set to `PNJ2K_PRESET_SECOND_LIFE`
/// takes Second Life's upload profile instead: layers of 600 and 2000
/// bytes and four times more up to an eighth of the raw image. The other
/// fields, `codestream` and `jp2` change the preset's parameters.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_encode_params {
    /// `sizeof(pnj2k_encode_params)`.
    pub struct_size: usize,
    /// The text of a comment (COM) marker segment, NUL-terminated UTF-8; NULL
    /// for none.
    ///
    /// It is written in ISO/IEC 8859-15 (Latin-9), as its registration says:
    /// text with a character Latin-9 does not have, or of more than 65,531
    /// characters, is `PNJ2K_INVALID_REQUEST`, and bytes that are not UTF-8
    /// are `PNJ2K_INVALID_ARGUMENT`. Empty text writes no segment, since none
    /// holds it (T.800 Table A.43).
    pub comment: *const c_char,
    /// `PNJ2K_ENCODE_REVERSIBLE`, `PNJ2K_ENCODE_FLIP_ROWS`,
    /// `PNJ2K_ENCODE_PACKET_LENGTHS` and `PNJ2K_ENCODE_FILL_TRANSPARENT`,
    /// or'd.
    ///
    /// Any other bit, a decode flag's included, is `PNJ2K_INVALID_ARGUMENT`.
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
    /// The last lossy layer's size as a fraction of the raw image's bytes.
    ///
    /// It is above 0 and at most 1, a layer as large as the raw image; 0 for
    /// an eighth. A fraction worth fewer than 600 bytes gives one lossy layer
    /// of 600 bytes. Any other value is `PNJ2K_INVALID_ARGUMENT`.
    pub rate: f32,
    /// The mean squared error per sample past which no more passes are added.
    ///
    /// The cap is colour's: an image's alpha, the second component of two or
    /// the fourth of four, takes passes up to each layer's size as with no
    /// cap.
    ///
    /// It is in 8-bit code values, above 0; 0 for no cap, the default of
    /// either preset, so that a zeroed struct fills every layer to its size.
    /// Any other value is `PNJ2K_INVALID_ARGUMENT`. Ignored when lossless.
    pub quality_cap: f32,
    /// A `pnj2k_preset`: the parameters the rest change.
    pub preset: u32,
    /// Number of encode threads, including the caller.
    ///
    /// Other threads read the image in, transform it and code its
    /// code-blocks beside the caller's. The bytes are those of an encode on
    /// the caller alone.
    ///
    /// What each thread past the first reserves counts against what the
    /// image allows its tile layouts, 16 bytes a sample and 64 MiB: the
    /// magnitudes of its largest code-block for one that codes, and the
    /// wavelet's working memory, a component's samples again, for one that
    /// transforms. An encode whose layouts come near that is
    /// `PNJ2K_INVALID_REQUEST` on many threads where it is taken on few.
    ///
    /// 0 or 1 uses only the caller. The count is capped at the machine's
    /// available parallelism, and an encode runs on no more threads than
    /// its image has work for: a small one on the caller's alone. Threads
    /// start for each encode unless the `parallel` feature is enabled,
    /// which retains a pool sized for the last encode.
    ///
    /// With `pool` set it is the most of the pool's threads the encode
    /// spreads over, and 0 is every one of them.
    ///
    /// The field was reserved, and zero, before it was this: a program
    /// built then encodes on its caller's thread, as it did.
    pub threads: u32,
    /// The codestream's parameters, past the preset's; NULL for the
    /// preset's.
    pub codestream: *const pnj2k_codestream_params,
    /// The header of a JP2 file to write around the codestream.
    ///
    /// NULL for a raw codestream.
    pub jp2: *const pnj2k_jp2_params,
    /// A pool from `pnj2k_pool_new` whose threads the encode spreads over,
    /// shared with every decode and encode given it; NULL for the encoder's
    /// own threads. It must stay valid until the encode returns.
    pub pool: *const crate::pnj2k_pool,
}

/// An image to encode: rows of interleaved samples.
///
/// The samples are of 8 bits, or of 9 to 16 bits in `uint16_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_source {
    /// `sizeof(pnj2k_source)`.
    pub struct_size: usize,
    /// The first row's first sample.
    pub pixels: *const u8,
    /// The buffer's size in bytes.
    ///
    /// It is at least `stride * (height - 1)` plus a row's bytes.
    pub size: usize,
    /// Bytes from one row to the next, at least a row's.
    ///
    /// 0 for rows packed together.
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Interleaved channels, 1 to 16.
    pub channels: u32,
    /// The samples' bits: 0 or 8 for bytes, 9 to 16 for `uint16_t`.
    ///
    /// Rows of `uint16_t` are in the machine's byte order, each sample below
    /// `1 << bits`, and an encode takes them as one component of that
    /// precision a channel. Resizing and filling under alpha take 8-bit rows
    /// only, and an opaque alpha channel of deeper rows is kept.
    pub bits: u32,
}

/// Bytes an encode or a transcode made, in memory from the encoder's or the
/// transcoder's allocator.
///
/// They are freed with `pnj2k_buffer_free`, which needs neither. The
/// caller zeroes the struct but for `struct_size` before an encode or a
/// transcode fills it, and frees it before another fills it again.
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

/// The parameters an encode starts from, for `pnj2k_encode_params.preset`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_preset {
    /// Part 1's defaults, so that a zeroed struct takes them.
    PNJ2K_PRESET_PART1 = 0,
    /// Second Life's upload profile, which Second Life and OpenSim viewers
    /// stream.
    PNJ2K_PRESET_SECOND_LIFE = 1,
}

/// `pnj2k_codestream_params.fields`: `tile_width`, `tile_height`,
/// `tile_x0` and `tile_y0` set.
pub const PNJ2K_CS_TILES: u64 = 0x1;
/// `pnj2k_codestream_params.fields`: `tile_parts` set.
pub const PNJ2K_CS_TILE_PARTS: u64 = 0x2;
/// `pnj2k_codestream_params.fields`: `tile_allocation` set.
pub const PNJ2K_CS_TILE_ALLOCATION: u64 = 0x4;
/// `pnj2k_codestream_params.fields`: `levels` set.
pub const PNJ2K_CS_LEVELS: u64 = 0x8;
/// `pnj2k_codestream_params.fields`: `colour_transform` set.
pub const PNJ2K_CS_COLOUR_TRANSFORM: u64 = 0x10;
/// `pnj2k_codestream_params.fields`: `block_width` and `block_height` set.
pub const PNJ2K_CS_CODE_BLOCKS: u64 = 0x20;
/// `pnj2k_codestream_params.fields`: `block_style` set.
pub const PNJ2K_CS_BLOCK_STYLE: u64 = 0x40;
/// `pnj2k_codestream_params.fields`: `precincts` and `precinct_count` set.
pub const PNJ2K_CS_PRECINCTS: u64 = 0x80;
/// `pnj2k_codestream_params.fields`: `progression` set.
pub const PNJ2K_CS_PROGRESSION: u64 = 0x100;
/// `pnj2k_codestream_params.fields`: `progression_changes` and
/// `progression_change_count` set.
pub const PNJ2K_CS_PROGRESSION_CHANGES: u64 = 0x200;
/// `pnj2k_codestream_params.fields`: `layers` and `layer_count` set.
pub const PNJ2K_CS_LAYERS: u64 = 0x400;
/// `pnj2k_codestream_params.fields`: `quantisation_style` set.
pub const PNJ2K_CS_QUANTISATION_STYLE: u64 = 0x800;
/// `pnj2k_codestream_params.fields`: `step` set.
pub const PNJ2K_CS_STEP: u64 = 0x1000;
/// `pnj2k_codestream_params.fields`: `guard_bits` set.
pub const PNJ2K_CS_GUARD_BITS: u64 = 0x2000;
/// `pnj2k_codestream_params.fields`: `markers` set.
pub const PNJ2K_CS_MARKERS: u64 = 0x4000;
/// `pnj2k_codestream_params.fields`: `profile` set.
pub const PNJ2K_CS_PROFILE: u64 = 0x8000;
/// `pnj2k_codestream_params.fields`: `components` and `component_count`
/// set.
pub const PNJ2K_CS_COMPONENTS: u64 = 0x1_0000;
/// `pnj2k_codestream_params.fields`: `roi` set.
pub const PNJ2K_CS_ROI: u64 = 0x2_0000;
/// `pnj2k_codestream_params.fields`: `comments` and `comment_count` set.
pub const PNJ2K_CS_COMMENTS: u64 = 0x4_0000;
/// `pnj2k_codestream_params.fields`: `registration` and
/// `registration_count` set.
pub const PNJ2K_CS_REGISTRATION: u64 = 0x8_0000;
/// `pnj2k_codestream_params.fields`: `ht_sets` set.
pub const PNJ2K_CS_HT_SETS: u64 = 0x10_0000;
/// `pnj2k_codestream_params.fields`: `weighting_strength` set.
pub const PNJ2K_CS_WEIGHTING_STRENGTH: u64 = 0x20_0000;
/// `pnj2k_codestream_params.fields`: `alpha_weight` set.
pub const PNJ2K_CS_ALPHA_WEIGHT: u64 = 0x40_0000;
/// `pnj2k_codestream_params.fields`: `drop_opaque_alpha` set.
pub const PNJ2K_CS_DROP_OPAQUE_ALPHA: u64 = 0x80_0000;

/// How a tile's packets are split into tile-parts, for
/// `pnj2k_codestream_params.tile_parts`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_tile_parts {
    /// One tile-part a tile.
    PNJ2K_TILE_PARTS_ONE = 0,
    /// A tile-part where the resolution changes.
    PNJ2K_TILE_PARTS_RESOLUTIONS = 1,
    /// A tile-part where the layer changes.
    PNJ2K_TILE_PARTS_LAYERS = 2,
    /// A tile-part where the component changes.
    PNJ2K_TILE_PARTS_COMPONENTS = 3,
}

/// How layer targets are met over the tiles, for
/// `pnj2k_codestream_params.tile_allocation`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_tile_allocation {
    /// One allocation over every tile, its tile-parts in Profile 0's order.
    PNJ2K_TILE_ALLOCATION_GLOBAL = 0,
    /// Each tile's layers allocated alone, at its share of each target.
    ///
    /// Its tile-parts are written together.
    PNJ2K_TILE_ALLOCATION_PER_TILE = 1,
}

/// How HT code-blocks (`PNJ2K_BLOCK_HT`) are written over several quality
/// layers, for `pnj2k_codestream_params.ht_sets`.
///
/// An HT code-block's passes come in HT sets of three, a cleanup pass and
/// two refinement passes, and each set codes the block over again
/// (T.814 Annex B): a decoder takes one.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_ht_sets {
    /// One HT set to a code-block, whole in one layer.
    ///
    /// The last layer is as good as one layer of its size, and a layer before
    /// it holds the code-blocks most worth their bytes and nothing of the
    /// rest. Every HTJ2K decoder reads it.
    PNJ2K_HT_SETS_SINGLE = 0,
    /// A layer may add refinement passes to a code-block's HT set, or send
    /// another set.
    ///
    /// Each layer is then nearer the best image for its size, and each after
    /// the first the poorer for the sets before it. Few decoders read more
    /// than one HT set of a code-block.
    PNJ2K_HT_SETS_MULTIPLE = 1,
}

/// `pnj2k_codestream_params.block_style`: the arithmetic coder bypassed
/// for the lower bit-planes' significance and refinement passes.
pub const PNJ2K_BLOCK_BYPASS: u32 = 0x01;
/// `pnj2k_codestream_params.block_style`: the coder's contexts reset after
/// each pass.
pub const PNJ2K_BLOCK_RESET: u32 = 0x02;
/// `pnj2k_codestream_params.block_style`: the coder terminated after each
/// pass.
pub const PNJ2K_BLOCK_TERMINATE_ALL: u32 = 0x04;
/// `pnj2k_codestream_params.block_style`: contexts formed from the current
/// stripe alone.
pub const PNJ2K_BLOCK_VERTICALLY_CAUSAL: u32 = 0x08;
/// `pnj2k_codestream_params.block_style`: predictable termination.
pub const PNJ2K_BLOCK_PREDICTABLE: u32 = 0x10;
/// `pnj2k_codestream_params.block_style`: a segmentation symbol after
/// each cleanup pass.
pub const PNJ2K_BLOCK_SEGMENTATION: u32 = 0x20;
/// `pnj2k_codestream_params.block_style`: HT code-blocks, in place of Part
/// 1's.
///
/// They are coded by the block coder of High-Throughput JPEG 2000 (ITU-T
/// T.814).
///
/// The codestream is then an HTJ2K one, and a JP2 header around it makes
/// a JPH file. Of the other flags it takes only
/// `PNJ2K_BLOCK_VERTICALLY_CAUSAL`, and over several quality layers its
/// code-blocks are written as `pnj2k_codestream_params.ht_sets` says.
pub const PNJ2K_BLOCK_HT: u32 = 0x40;

/// `pnj2k_codestream_params.markers`: a start of packet marker segment
/// before each packet.
pub const PNJ2K_MARKER_SOP: u32 = 0x01;
/// `pnj2k_codestream_params.markers`: an end of packet header marker after
/// each packet header.
pub const PNJ2K_MARKER_EPH: u32 = 0x02;
/// `pnj2k_codestream_params.markers`: tile-part lengths in the main header.
pub const PNJ2K_MARKER_TLM: u32 = 0x04;
/// `pnj2k_codestream_params.markers`: packet lengths in each tile-part
/// header.
pub const PNJ2K_MARKER_PLT: u32 = 0x08;
/// `pnj2k_codestream_params.markers`: packet lengths in the main header.
pub const PNJ2K_MARKER_PLM: u32 = 0x10;
/// `pnj2k_codestream_params.markers`: packet headers in the main header.
pub const PNJ2K_MARKER_PPM: u32 = 0x20;
/// `pnj2k_codestream_params.markers`: packet headers in each tile-part
/// header.
pub const PNJ2K_MARKER_PPT: u32 = 0x40;

/// The restrictions a codestream declares and keeps to, for
/// `pnj2k_codestream_params.profile`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_profile {
    /// Part 1's limits alone (Rsiz 0).
    PNJ2K_PROFILE_UNRESTRICTED = 0,
    /// Profile 0 (T.800 Table A.45).
    PNJ2K_PROFILE_0 = 1,
    /// Profile 1.
    PNJ2K_PROFILE_1 = 2,
}

/// How the 9/7 wavelet's steps are signalled, for
/// `pnj2k_codestream_params.quantisation_style`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_quantisation_style {
    /// Each subband's step written.
    PNJ2K_QUANTISATION_EXPOUNDED = 0,
    /// The lowest subband's step written, the others derived from it.
    PNJ2K_QUANTISATION_DERIVED = 1,
}

/// What a quality layer holds, for `pnj2k_layer.kind`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_layer_kind {
    /// Every pass: lossless where the wavelet is reversible. `value` is
    /// ignored.
    PNJ2K_LAYER_ALL = 0,
    /// The output's bytes from its start to the layer's end, `value` a
    /// whole number.
    PNJ2K_LAYER_BYTES = 1,
    /// The passes that remove at least `value` weighted squared error per
    /// byte.
    ///
    /// The error is in 8-bit code values.
    PNJ2K_LAYER_SLOPE = 2,
    /// The passes that bring the image's PSNR to `value` decibels.
    PNJ2K_LAYER_PSNR = 3,
}

/// One quality layer's target.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_layer {
    /// `sizeof(pnj2k_layer)`.
    pub struct_size: usize,
    /// A `pnj2k_layer_kind`.
    pub kind: u32,
    /// Must be zero; reserved for a later field.
    pub reserved: u32,
    /// The target, as `kind` says.
    pub value: f64,
}

/// A progression order change (POC).
///
/// It gives the packets of the layers below `layer_end`, the resolutions
/// from `resolution_start` up to `resolution_end` and the components from
/// `component_start` up to `component_end`, in `progression`'s order.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_progression_change {
    /// `sizeof(pnj2k_progression_change)`.
    pub struct_size: usize,
    /// A `pnj2k_progression`.
    pub progression: u32,
    /// The first resolution, 0 to 32.
    pub resolution_start: u32,
    /// The resolution past the last, up to 33.
    pub resolution_end: u32,
    /// The first component.
    pub component_start: u32,
    /// The component past the last, up to 16,384.
    pub component_end: u32,
    /// The layer past the last, up to 65,535.
    pub layer_end: u32,
}

/// `pnj2k_component_params.fields`: `levels` set.
pub const PNJ2K_COMP_LEVELS: u64 = 0x1;
/// `pnj2k_component_params.fields`: `reversible` set.
pub const PNJ2K_COMP_REVERSIBLE: u64 = 0x2;
/// `pnj2k_component_params.fields`: `block_width` and `block_height` set.
pub const PNJ2K_COMP_CODE_BLOCKS: u64 = 0x4;
/// `pnj2k_component_params.fields`: `block_style` set.
pub const PNJ2K_COMP_BLOCK_STYLE: u64 = 0x8;
/// `pnj2k_component_params.fields`: `precincts` and `precinct_count` set.
pub const PNJ2K_COMP_PRECINCTS: u64 = 0x10;
/// `pnj2k_component_params.fields`: `quantisation_style`, `step` and
/// `guard_bits` set, together.
pub const PNJ2K_COMP_QUANTISATION: u64 = 0x20;

/// One component's own coding parameters (COC, QCC), in place of the image's.
///
/// They take the image's place where `fields` names them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_component_params {
    /// `sizeof(pnj2k_component_params)`.
    pub struct_size: usize,
    /// The `PNJ2K_COMP_*` members set; the rest are the image's.
    pub fields: u64,
    /// The component.
    pub component: u32,
    /// Decomposition levels, 0 to 32.
    pub levels: u32,
    /// Non-zero for the reversible 5/3 wavelet, zero for the 9/7.
    pub reversible: u32,
    /// Code-block width, a power of two from 4 to 1024.
    pub block_width: u32,
    /// Code-block height, likewise, at most 4096 samples a block.
    pub block_height: u32,
    /// `PNJ2K_BLOCK_*` flags, or'd.
    pub block_style: u32,
    /// A `pnj2k_quantisation_style`.
    pub quantisation_style: u32,
    /// The fewest guard bits, 0 to 7.
    pub guard_bits: u32,
    /// The base quantisation step, as a fraction of the component's range.
    pub step: f64,
    /// Precinct exponents, width then height: `2 * precinct_count` bytes.
    ///
    /// There is one pair a resolution from the lowest, the last repeated.
    pub precincts: *const u8,
    /// The pairs `precincts` holds.
    pub precinct_count: usize,
}

/// A region of interest, coded first (T.800 Annex H).
///
/// It is rectangles on the reference grid, a mask over the image, or both.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_roi {
    /// `sizeof(pnj2k_roi)`.
    pub struct_size: usize,
    /// Rectangles, each `x0`, `y0`, width and height on the reference
    /// grid; `4 * rect_count` values.
    pub rects: *const u32,
    /// The rectangles `rects` holds.
    pub rect_count: usize,
    /// A mask over the image's area, row after row, non-zero inside; NULL,
    /// with `mask_width` and `mask_height` 0, for none.
    pub mask: *const u8,
    /// The mask's width, the image's.
    pub mask_width: u32,
    /// The mask's height, the image's.
    pub mask_height: u32,
    /// The components the region applies to; NULL, with `component_count`
    /// 0, for every one.
    pub components: *const u16,
    /// The components `components` holds.
    pub component_count: usize,
}

/// The codestream's parameters, past the preset's.
///
/// Each member counts only where `fields` names it, so that 0 never has to
/// mean the default where 0 is a value.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_codestream_params {
    /// `sizeof(pnj2k_codestream_params)`.
    pub struct_size: usize,
    /// The `PNJ2K_CS_*` members set; the rest are the preset's.
    pub fields: u64,
    /// Tile width on the reference grid; 0, with `tile_height` 0, for one
    /// tile.
    pub tile_width: u32,
    /// Tile height.
    pub tile_height: u32,
    /// The tile grid's origin, at or before the image's.
    pub tile_x0: u32,
    /// See `tile_x0`.
    pub tile_y0: u32,
    /// A `pnj2k_tile_parts`.
    pub tile_parts: u32,
    /// A `pnj2k_tile_allocation`.
    pub tile_allocation: u32,
    /// Decomposition levels, 0 to 32.
    pub levels: u32,
    /// Non-zero for the colour transform over the first three components,
    /// zero for none.
    pub colour_transform: u32,
    /// Code-block width, a power of two from 4 to 1024.
    pub block_width: u32,
    /// Code-block height, likewise, at most 4096 samples a block.
    pub block_height: u32,
    /// `PNJ2K_BLOCK_*` flags, or'd.
    pub block_style: u32,
    /// A `pnj2k_progression`.
    pub progression: u32,
    /// A `pnj2k_quantisation_style`.
    pub quantisation_style: u32,
    /// The fewest guard bits, 0 to 7.
    pub guard_bits: u32,
    /// `PNJ2K_MARKER_*` flags, or'd.
    pub markers: u32,
    /// A `pnj2k_profile`.
    pub profile: u32,
    /// The base quantisation step, as a fraction of each component's range.
    pub step: f64,
    /// Precinct exponents, width then height: `2 * precinct_count` bytes.
    ///
    /// There is one pair a resolution from the lowest, the last repeated.
    pub precincts: *const u8,
    /// The pairs `precincts` holds.
    pub precinct_count: usize,
    /// Progression order changes, in place of `progression`.
    pub progression_changes: *const pnj2k_progression_change,
    /// The changes `progression_changes` holds.
    pub progression_change_count: usize,
    /// The quality layers, one target each, 1 to 65,535.
    pub layers: *const pnj2k_layer,
    /// The layers `layers` holds.
    pub layer_count: usize,
    /// Components' own parameters, each component once.
    pub components: *const pnj2k_component_params,
    /// The components `components` holds.
    pub component_count: usize,
    /// A region of interest, where `fields` holds `PNJ2K_CS_ROI`, which a
    /// NULL `roi` fails with `PNJ2K_INVALID_ARGUMENT`.
    pub roi: *const pnj2k_roi,
    /// Comments, written after `pnj2k_encode_params.comment`.
    ///
    /// Each `pnj2k_comment`'s `data` and `len` are its bytes, and its
    /// `registration` is 0 for binary data or 1 for UTF-8 text, written in
    /// ISO/IEC 8859-15. One of no bytes writes no segment.
    pub comments: *const pnj2k_comment,
    /// The comments `comments` holds.
    pub comment_count: usize,
    /// Component registration offsets (CRG): `2 * registration_count` values.
    ///
    /// There is one pair a component, x then y in 65,536ths of a sample.
    pub registration: *const u16,
    /// The pairs `registration` holds.
    pub registration_count: usize,
    /// A `pnj2k_ht_sets`: how HT code-blocks are written over several
    /// quality layers.
    pub ht_sets: u32,
    /// Non-zero to leave out an alpha channel that is opaque everywhere, as
    /// Second Life's preset does; zero to keep it.
    ///
    /// The alpha is the second of two channels or the fourth of four, of a
    /// source of 8-bit rows.
    pub drop_opaque_alpha: u32,
    /// How strongly `pnj2k_encode_params.weighting` is applied, from 0 to
    /// 1: the power each of its weights is raised to.
    ///
    /// Part 1's preset has 1 and Second Life's 0.5.
    pub weighting_strength: f64,
    /// How many times alpha's squared error counts against colour's as each
    /// layer's passes are chosen, from 1/64 to 64.
    ///
    /// Part 1's preset has 1 and Second Life's 1.5. Lossy colour only.
    pub alpha_weight: f64,
}

/// `pnj2k_jp2_params.flags`: the image header box says the colour space is
/// unknown (UnkC).
///
/// That is, not known to be right.
pub const PNJ2K_JP2_COLOURSPACE_UNKNOWN: u32 = 1;

/// One channel of a JP2 file's component mapping.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_channel_mapping {
    /// `sizeof(pnj2k_channel_mapping)`.
    pub struct_size: usize,
    /// The codestream component.
    pub component: u32,
    /// The palette column the component indexes, or -1 for the component
    /// as it is.
    pub palette_column: i32,
}

/// One entry of a JP2 file's channel definitions.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_channel_definition {
    /// `sizeof(pnj2k_channel_definition)`.
    pub struct_size: usize,
    /// The channel.
    pub channel: u32,
    /// 0 colour, 1 opacity, 2 premultiplied opacity, 65535 unspecified.
    ///
    /// An opacity channel of either kind comes of an unsigned component or
    /// palette column: a signed one is `PNJ2K_INVALID_REQUEST` (T.800 Table
    /// I.16), and so is a second for one colour, its own or the whole
    /// image's (I.5.3.6).
    pub kind: u32,
    /// The colour it is associated with, 1-based; 0 the whole image,
    /// 65535 none.
    pub association: u32,
    /// Must be zero; reserved for a later field.
    pub reserved: u32,
}

/// A grid resolution: each axis's numerator, denominator and power of ten.
///
/// An axis has (N / D) * 10^E reference grid points per metre.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_resolution {
    /// `sizeof(pnj2k_resolution)`.
    pub struct_size: usize,
    /// The vertical numerator, up to 65,535.
    pub vertical_numerator: u32,
    /// The vertical denominator, 1 to 65,535.
    pub vertical_denominator: u32,
    /// The vertical exponent, -128 to 127.
    pub vertical_exponent: i32,
    /// The horizontal numerator.
    pub horizontal_numerator: u32,
    /// The horizontal denominator.
    pub horizontal_denominator: u32,
    /// The horizontal exponent.
    pub horizontal_exponent: i32,
}

/// The header of a JP2 file to write around the codestream.
///
/// A zeroed struct takes the default colour specification, sRGB for three colour
/// channels or more and greyscale for fewer, defines the channels of an
/// image that has more of them than its colour space has colours, the
/// colours in order and the rest of unspecified type (T.800 I.5.3.6), and
/// writes nothing more.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_jp2_params {
    /// `sizeof(pnj2k_jp2_params)`.
    pub struct_size: usize,
    /// `PNJ2K_JP2_COLOURSPACE_UNKNOWN`, or 0.
    pub flags: u32,
    /// An enumerated colour space: 16 sRGB, 17 greyscale or 18 sYCC.
    ///
    /// 0 for the default, or for `icc`. The default and each of these take
    /// colour channels of unsigned values alone (T.800 Table I.10): a signed
    /// one is `PNJ2K_INVALID_REQUEST` unless `icc` is given.
    pub enumerated: u32,
    /// A restricted ICC profile's bytes, in place of `enumerated`; NULL,
    /// with `icc_len` 0, for none.
    pub icc: *const u8,
    /// The bytes `icc` holds.
    pub icc_len: usize,
    /// The palette's columns, as the palette box writes them; NULL, with
    /// `palette_column_count` and `palette_value_count` 0, for no palette.
    ///
    /// Each is a precision less 1 in the low seven bits, with the high bit
    /// set where signed.
    pub palette_columns: *const u8,
    /// The columns `palette_columns` holds, 1 to 255.
    pub palette_column_count: usize,
    /// The palette's values, entry by entry.
    ///
    /// There are as many entries as there are whole rows of columns.
    pub palette_values: *const i64,
    /// The values `palette_values` holds.
    pub palette_value_count: usize,
    /// How the channels come from the components, with a palette.
    pub mapping: *const pnj2k_channel_mapping,
    /// The channels `mapping` holds.
    pub mapping_count: usize,
    /// Channel definitions, or NULL if none are supplied.
    ///
    /// Undefined channels are assigned unclaimed colours in order, so the
    /// written box defines every channel. Supplying only the alpha definition
    /// is enough.
    pub channels: *const pnj2k_channel_definition,
    /// The definitions `channels` holds.
    pub channel_count: usize,
    /// The resolution the image was captured at; NULL for none.
    pub capture_resolution: *const pnj2k_resolution,
    /// The resolution it is meant to be displayed at; NULL for none.
    pub display_resolution: *const pnj2k_resolution,
}

/// One component of a planar image to encode, at its own size.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_component_source {
    /// `sizeof(pnj2k_component_source)`.
    pub struct_size: usize,
    /// The first row's first sample.
    pub samples: *const c_void,
    /// The buffer's size in bytes.
    pub size: usize,
    /// Bytes from one row to the next, a whole number of samples.
    ///
    /// It is at least a row's; 0 for rows packed together.
    pub stride: usize,
    /// A `pnj2k_sample_type` of integers.
    pub sample_type: u32,
    /// Width in samples.
    pub width: u32,
    /// Height in samples.
    pub height: u32,
    /// Bits per sample, 1 to 38.
    pub precision: u32,
    /// Non-zero where the samples are signed.
    pub is_signed: u32,
    /// Horizontal subsampling: one sample every `dx` reference grid points,
    /// 1 to 255; 0 for 1.
    pub dx: u32,
    /// Vertical subsampling, likewise.
    pub dy: u32,
    /// Must be zero; reserved for a later field.
    pub reserved: u32,
}

/// A planar image to encode: its area on the reference grid and its
/// components.
///
/// Each component is sized from the area as T.800 B.2 has it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_components {
    /// `sizeof(pnj2k_components)`.
    pub struct_size: usize,
    /// The image's width on the reference grid.
    pub width: u32,
    /// The image's height on the reference grid.
    pub height: u32,
    /// The image's origin on the reference grid.
    pub x0: u32,
    /// See `x0`.
    pub y0: u32,
    /// The components, 1 to 16,384.
    pub components: *const pnj2k_component_source,
    /// The components `components` holds.
    pub count: usize,
}

/// Which quality layers a transcode writes, and how a code-block's passes
/// lie over them, for `pnj2k_transcode_params.layers`.
///
/// Each decodes at full quality to the samples the input decodes to.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum pnj2k_transcode_layers {
    /// One layer: each code-block's passes in its precinct's first packet,
    /// as one HT set.
    ///
    /// The fewest packets, and a codestream in the order of its
    /// resolutions where the input's progression puts layers first, so
    /// that a prefix holds the lowest resolutions whole.
    PNJ2K_TRANSCODE_LAYERS_ONE = 0,
    /// The input's layers and packets, one HT set to a code-block, at its
    /// last cleanup pass: the transcoding of T.814 8.8, named in a CPF
    /// marker segment.
    ///
    /// A decode of fewer layers than the input has lacks every code-block
    /// whose last cleanup pass lies in a later layer.
    PNJ2K_TRANSCODE_LAYERS_KEPT = 1,
    /// The input's layers and packets, each layer decoding to what the
    /// input's does: a layer that takes a code-block past the HT set it
    /// has sends another, whole (T.814 Annex B). Named in a CPF marker
    /// segment.
    ///
    /// Each set codes the block over again, so a codestream of many layers
    /// takes several times the bytes, and some decoders read one HT set of
    /// a code-block only. `pnj2k_transcode_report.code_blocks_inexact`
    /// counts the code-blocks of which a layer decodes otherwise than the
    /// input's.
    PNJ2K_TRANSCODE_LAYERS_EXACT = 2,
}

/// What a transcode writes, and the threads it spreads over.
///
/// All zeros but `struct_size` are the defaults: one layer, no bound on
/// the HT magnitudes but the codestream's, on the caller's thread.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_transcode_params {
    /// `sizeof(pnj2k_transcode_params)`.
    pub struct_size: usize,
    /// A `pnj2k_transcode_layers`.
    pub layers: u32,
    /// The MAGB parameter B to hold the HT cleanup magnitudes to (T.814
    /// 8.7.3), as a decoder that claims a bound of B reads them; 0 for no
    /// bound but the codestream's.
    ///
    /// As few of each code-block's last passes are dropped as that takes
    /// (T.814 8.8), and `pnj2k_transcode_report.passes_dropped` counts
    /// them. B lies from 8 to 74; between the values a CAP marker segment
    /// can say (8 to 27, then 31 to 71 in fours, and 74), it is taken down
    /// to the one below. Other values up to 255 are
    /// `PNJ2K_INVALID_REQUEST`, and larger ones, past the field's range,
    /// `PNJ2K_INVALID_ARGUMENT`.
    pub magnitude_bound: u32,
    /// Number of transcode threads, including the caller.
    ///
    /// Each tile's code-blocks are decoded and coded again on them beside
    /// the caller's, a tile of fewer than about 32,000 samples on the
    /// caller's alone; the packet headers are read, and the packets and
    /// marker segments written, on the caller's. The bytes are those of a
    /// transcode on the caller alone.
    ///
    /// What each thread past the first reserves, a code-block decoder's
    /// buffers and the magnitudes of the largest code-block, counts
    /// against the codestream's `max_decoded_bytes`: a transcode is
    /// `PNJ2K_LIMIT_EXCEEDED` on many threads only where that limit is
    /// below a few hundred kilobytes a thread.
    ///
    /// 0 or 1 uses only the caller. The count is capped at the machine's
    /// available parallelism. Threads start for each transcode unless the
    /// `parallel` feature is enabled, which retains a pool sized for the
    /// last transcode.
    ///
    /// With `pool` set it is the most of the pool's threads the transcode
    /// spreads over, and 0 is every one of them.
    pub threads: u32,
    /// Must be zero; reserved for a later field.
    pub reserved: u32,
    /// A pool from `pnj2k_pool_new` whose threads the transcode spreads
    /// over, shared with every decode, encode and transcode given it; NULL
    /// for the transcoder's own threads. It must stay valid until the
    /// transcode returns.
    pub pool: *const crate::pnj2k_pool,
}

/// What a transcode did.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct pnj2k_transcode_report {
    /// `sizeof(pnj2k_transcode_report)`.
    pub struct_size: usize,
    /// The code-blocks that held a coding pass.
    pub code_blocks: u64,
    /// The coding passes dropped to keep to `magnitude_bound`.
    pub passes_dropped: u64,
    /// The code-blocks that lost a pass to `magnitude_bound`.
    pub code_blocks_dropping: u64,
    /// The HT sets written beyond one a code-block.
    pub extra_ht_sets: u64,
    /// The code-blocks of which a layer of `PNJ2K_TRANSCODE_LAYERS_EXACT`
    /// decodes otherwise than the input's, beyond the passes
    /// `passes_dropped` counts; 0 where every layer decodes as the input's
    /// does.
    ///
    /// A layer that ends within a bit-plane's passes takes the HT set of
    /// that plane that a later layer goes on to take, coded as the later
    /// layer decodes it. Where the input's encoder cut the codeword segment
    /// the earlier layer ends inside short, no one set decodes as both. The
    /// full quality is the input's.
    pub code_blocks_inexact: u64,
    /// The quality layers the input held whole: as many as it has, unless
    /// it is a prefix; of a codestream whose tiles have layers of their
    /// own, the most a tile has. A prefix holds a layer whole where every
    /// tile that has it does: a tile of fewer layers, all whole, takes none
    /// from the others. 0 only for a prefix of an HTJ2K input that holds
    /// none whole, which passes through all the same
    /// (`PNJ2K_TRANSCODE_PASSED_THROUGH`).
    pub layers_held: u32,
    /// The quality layers written: of the most any tile has. Of an input
    /// passed through, those its headers give, more than `layers_held`
    /// where it is a prefix that holds some of them in part or not at all.
    pub layers: u32,
    /// The MAGB parameter B that the output's CAP marker segment gives
    /// (T.814 8.7.3): the least that holds every HT cleanup pass written.
    pub magnitude_bound: u32,
    /// What the transcode repaired of what a lenient decode of the input
    /// works around, so that the output conforms and decodes as the input
    /// does, and what it carried into the output, which then decodes as the
    /// input does in lenient mode alone: the `PNJ2K_TRANSCODE_*` flags,
    /// or'd; 0 for neither.
    ///
    /// Each flag is a bit whose value stays as it is from release to
    /// release; a library newer than the header may set a bit the header
    /// names no flag for. Bit 12 is reserved. The flags of
    /// `PNJ2K_TRANSCODE_CARRIED` are what is carried rather than repaired.
    /// Before the field had flags it was reserved, and written zero.
    pub repairs: u32,
}

/// `pnj2k_transcode_report.repairs`: marker segments written again from
/// what a lenient parse took of the input's, where the parse worked around
/// damage to them.
///
/// SIZ, the coding parameters of the main header and of each tile whose own
/// differ, comments and registration offsets go in segments that conform; a
/// segment the parse skipped (misplaced, unknown, superseded or of a value
/// it does not take) is left out, and a bit or value it reads as another is
/// written as it reads it; each tile's tile-parts are written in the order
/// a decode reads them, numbered and of lengths as they are written. Also
/// where some tiles apply the main header's colour transform and others
/// skip it, which a tile COD that names none then says (Ccap15 bit 11 set
/// to match).
pub const PNJ2K_TRANSCODE_HEADERS: u32 = 1;
/// `pnj2k_transcode_report.repairs`: tiles the codestream holds no
/// tile-part of, each written as a tile-part of no packets.
///
/// A lenient decode warns `PNJ2K_WARNING_MISSING_TILE` or
/// `PNJ2K_WARNING_NO_TILE_PARTS` of them, and the tile-part written decodes
/// as the missing tile does, to the middle of each component's range.
pub const PNJ2K_TRANSCODE_MISSING_TILES: u32 = 0x2;
/// `pnj2k_transcode_report.repairs`: packets written again from what a
/// lenient read of them recovers.
///
/// A packet a damage leaves unread (`PNJ2K_WARNING_BAD_PACKET_HEADER`), and
/// each the read passes over to take up again at a later tile-part's SOP
/// marker segment, is written empty, as a decode gives it nothing, so that
/// those read after it keep their places; bytes no packet takes
/// (`PNJ2K_WARNING_TRAILING_PACKET_DATA`) are left out; an EPH marker the
/// coding style promises (`PNJ2K_WARNING_MISSING_EPH`) is put in; and packed
/// headers' marker segments are ended with whole headers
/// (`PNJ2K_WARNING_PACKED_HEADER_SPLIT`).
pub const PNJ2K_TRANSCODE_PACKETS: u32 = 0x4;
/// `pnj2k_transcode_report.repairs`: code-blocks coded again from what a
/// lenient decode recovers of them, conforming.
///
/// Data that holds a marker (`PNJ2K_WARNING_MARKER_IN_CODE_BLOCK`) or a raw
/// segment that ends with 0xFF (`PNJ2K_WARNING_BAD_TERMINATION`) is read as
/// the decode reads it; a block of more passes than its bit-planes allow
/// (`PNJ2K_WARNING_TOO_MANY_PASSES`) or of a wrong segmentation symbol
/// (`PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL`) is ended where the decode ends
/// it, and one of no bit-plane left out; and background coefficients with
/// bits from 2^Mb under a region-of-interest shift
/// (`PNJ2K_WARNING_BACKGROUND_PAST_MB`) have those bits cut, as the decode
/// cuts them (T.800 H.1).
pub const PNJ2K_TRANSCODE_CODE_BLOCKS: u32 = 0x8;
/// `pnj2k_transcode_report.repairs`: a colour transform that a decode of a
/// tile skips (`PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED`), written as none.
///
/// It is written so in the main header's COD where every tile that takes it
/// skips it, and otherwise in a COD of the tile's own.
pub const PNJ2K_TRANSCODE_COLOUR_TRANSFORM: u32 = 0x10;
/// `pnj2k_transcode_report.repairs`, carried: a colour transform of
/// components of other bit depths (`PNJ2K_WARNING_COLOUR_TRANSFORM_DEPTH`).
///
/// T.800 G.2 and G.3 do not allow it, and a lenient decode applies it all
/// the same. No marker segment says what that decode does but the one the
/// input has, which the output keeps: a lenient decode of the output
/// applies it as one of the input does, and a strict decode refuses it.
pub const PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH: u32 = 0x20;
/// `pnj2k_transcode_report.repairs`: a tile's packets in RPCL or PCRL order
/// over a component whose samples are not a power of two apart, written in
/// CPRL order.
///
/// T.800 B.12.1.3 and B.12.1.4 do not allow the order, which a decode reads
/// as B.12's loops give it all the same, warning
/// `PNJ2K_WARNING_PROGRESSION_SAMPLING`. The output's headers are made
/// again, the tile given a progression of CPRL alone, which asks nothing of
/// the sampling, and its packets written in that order in its first
/// tile-part, each the read took as it was and the rest empty, as a decode
/// gives them nothing.
pub const PNJ2K_TRANSCODE_PROGRESSION_SAMPLING: u32 = 0x40;
/// `pnj2k_transcode_report.repairs`: a tile whose progression changes give
/// more volumes than the codestream's limits allow, cut to those walked.
///
/// A decode walks the first the limits allow, warning
/// `PNJ2K_WARNING_TOO_MANY_VOLUMES`: the output's headers are made again
/// with those alone, and the packets the decode read.
pub const PNJ2K_TRANSCODE_PROGRESSION_VOLUMES: u32 = 0x80;
/// `pnj2k_transcode_report.repairs`: JP2 boxes a lenient parse read past,
/// the JPH file's boxes written afresh from what it read of the header box.
///
/// The parse warns `PNJ2K_WARNING_MISSING_BOX`,
/// `PNJ2K_WARNING_MISPLACED_BOX` or `PNJ2K_WARNING_INVALID_BOX` of such a
/// box; the boxes are written so too where the JP2 file writer refuses what
/// a header box the parse read says. They say what a lenient decode uses of
/// the header box, so that a decode into pixels gives what one of the input
/// does: a palette the decode does not apply goes, and the channel
/// definitions say the channels in the order the decode gives them.
pub const PNJ2K_TRANSCODE_BOXES: u32 = 0x100;
/// `pnj2k_transcode_report.repairs`, carried: the input is HTJ2K already,
/// an HTJ2K codestream or a JPH file, and the output is the input as it is.
///
/// That is after a decode of it in the codestream's mode, whose warnings
/// the transcoder keeps. It carries what the input has: a strict decode of
/// it refuses what one of the input refuses.
pub const PNJ2K_TRANSCODE_PASSED_THROUGH: u32 = 0x200;
/// `pnj2k_transcode_report.repairs`, carried: what a JP2 file's header box
/// says that a JPH file has no way to say, left out of the output's boxes.
///
/// That is channel definitions of a kind T.800 Table I.16 reserves, a
/// second definition of one channel, opacity a JPH file cannot hold (T.814
/// D.6.1: one channel at most, of the whole image), a colour specification
/// the JP2 file writer cannot write (the colour space is then said to be
/// unknown), and, where the writer refuses the rest, every channel
/// definition and the palette. The codestream's samples are as they were; a
/// decode into pixels may give them otherwise than one of the input.
pub const PNJ2K_TRANSCODE_BOXES_LEFT_OUT: u32 = 0x400;
/// `pnj2k_transcode_report.repairs`: a region-of-interest shift past T.814
/// A.5's 37, which HTJ2K does not allow, lowered to 37 or less.
///
/// It is lowered to the least that still sets the region apart from the
/// background, every subband's Mb (T.800 H.2), which is 37 at the most.
/// The output takes the region's coefficients down by the difference before
/// it codes them, which a decode under the lower shift gives back as one
/// under the input's does, and its RGN marker segments say the lower shift.
pub const PNJ2K_TRANSCODE_REGION_SHIFT: u32 = 0x800;
// Bit 12 of `pnj2k_transcode_report.repairs` is reserved.
/// `pnj2k_transcode_report.repairs`, carried: background bits past Mb in
/// a code-block where cut they leave a coefficient no HT set codes.
///
/// The bits are a background coefficient's from 2^Mb under a
/// region-of-interest shift past Mb, which a lenient decode cuts (T.800
/// H.1, `PNJ2K_WARNING_BACKGROUND_PAST_MB`). The coefficient is one a
/// SigProp pass made significant whose significant neighbours the cut took
/// to zero, beside others decoded to a bit-plane above it: an HT set's
/// SigProp pass reaches no sample without a significant neighbour. The
/// block is coded as it was, so that a lenient decode of the output cuts
/// those bits as one of the input does; a strict decode refuses it.
pub const PNJ2K_TRANSCODE_BACKGROUND_BITS: u32 = 0x2000;
/// `pnj2k_transcode_report.repairs`: the flags of what is carried rather
/// than repaired, which a strict decode of the output then refuses, or of
/// an HTJ2K input passed through, which carries whatever it has.
///
/// `repairs & PNJ2K_TRANSCODE_CARRIED` is not zero where something was
/// carried.
pub const PNJ2K_TRANSCODE_CARRIED: u32 = 0x2620;

// Every constant is a literal, which generators of other languages'
// bindings read where they pass an expression over.
const _: () = assert!(
    PNJ2K_TRANSCODE_CARRIED
        == PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH
            | PNJ2K_TRANSCODE_PASSED_THROUGH
            | PNJ2K_TRANSCODE_BOXES_LEFT_OUT
            | PNJ2K_TRANSCODE_BACKGROUND_BITS,
    "PNJ2K_TRANSCODE_CARRIED is the flags of what is carried"
);
