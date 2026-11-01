/* SPDX-License-Identifier: MIT OR Apache-2.0 */

/*
 * pnj2k: a JPEG 2000 Part 1 decoder, and an encoder for Second Life's
 * upload profile.
 *
 * ABI
 *   Check pnj2k_abi_version() == PNJ2K_ABI_VERSION once, before any other
 *   call. The structs' layouts are those of 64-bit targets.
 *
 * Structs
 *   Every struct opens with struct_size, which the caller sets to sizeof
 *   the struct before passing it, whether the library reads it or fills
 *   it: zero the struct, then set struct_size, and every field has its
 *   default. Fields named reserved must be zero, and the library writes
 *   them zero. Fields that hold an enumeration's value are uint32_t, and
 *   so is pnj2k_status, so that a program never holds a value outside an
 *   enumeration's range.
 *
 * Statuses and messages
 *   Every function that can fail returns a pnj2k_status, PNJ2K_OK being 0.
 *   A call on a decoder keeps the message of its failure, which
 *   pnj2k_decoder_last_error returns, and the warnings of its success; they
 *   last until the next parse, extend, reach, image info or decode on that
 *   decoder, or its free. A call on an encoder keeps the message of its
 *   failure, which pnj2k_encoder_last_error returns, until the next encode
 *   or resize on that encoder, or its free. Calls that take neither keep no
 *   message: pnj2k_status_message describes their status.
 *
 * Ownership
 *   The library keeps no pointer it is handed past the call, but the
 *   allocator's functions and user pointer, which a decoder or encoder and
 *   what it hands out keep. Each object it makes is freed with its own
 *   _free function, which ignores NULL: decoders, encoders, codestreams,
 *   planes and cancellation tokens. Memory it hands out comes from the
 *   allocator of the decoder or encoder that made it, outlives that decoder
 *   or encoder, and is freed with its own function: an image's pixels with
 *   pnj2k_image_free, planes with pnj2k_planes_free, an encode's bytes with
 *   pnj2k_buffer_free. A struct holding such memory must be freed before a
 *   call fills it again, which the call refuses otherwise. A comment's bytes
 *   last until its codestream is extended or freed; a plane's samples until
 *   the planes are freed.
 *
 * Threads
 *   A decoder or an encoder is used by one thread at a time: a program
 *   makes one for each thread. Any number of threads may decode from, ask
 *   the reach of, or query one codestream at once; extending it needs it
 *   alone. Planes are read by any number of threads at once and freed
 *   once. A cancellation token is raised or reset from any thread. Every
 *   object may be freed on any thread; an allocator's allocate runs on the
 *   thread of the call that allocates, and its deallocate on whichever
 *   thread frees.
 *
 * Failures
 *   Every pointer is checked for NULL, every struct_size and reserved
 *   field, and every size and stride against what it describes; a pointer
 *   that is not NULL must be valid. No panic crosses the boundary: a bug
 *   inside the library returns PNJ2K_INTERNAL and resets the decoder or
 *   encoder it happened in. The library aborts only where the system
 *   allocator fails to provide its working memory.
 */

#ifndef PNJ2K_H
#define PNJ2K_H

/* Generated from crates/pnj2k-capi by `cargo xtask header`; do not edit. */

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/**
 * The version of the ABI this library implements.
 *
 * It increases with every change that would break a program built against
 * an earlier header.
 */
#define PNJ2K_ABI_VERSION 2

/**
 * `pnj2k_decode_params.flags`: writes the last row first, as images
 * bottom-up in memory want. Not `PNJ2K_ENCODE_FLIP_ROWS`, the encode
 * flag, which a decode refuses.
 */
#define PNJ2K_FLIP_ROWS 1

/**
 * `pnj2k_decode_params.flags`: runs the irreversible (9/7) wavelet in
 * 16-bit fixed point for components of up to 8 bits, within about a code
 * value of the default floating point.
 */
#define PNJ2K_FIXED_POINT 2

/**
 * `pnj2k_decode_params.flags`: gives planes floating-point samples,
 * unrounded and unclamped, rather than integers.
 */
#define PNJ2K_FLOAT_PLANES 4

/**
 * The alignment of the memory a decoder allocates for the caller, and that
 * it asks a caller's allocator for.
 */
#define PNJ2K_ALIGNMENT 16

/**
 * The entries of `pnj2k_reach.layers`: discarding none to 32 levels.
 */
#define PNJ2K_REACH_LEVELS 33

/**
 * `pnj2k_encode_params.flags`: lossless, with the 5/3 wavelet and the
 * reversible colour transform, and an unbounded last layer.
 *
 * The encode flags start at bit 16 and the decode flags at bit 0, so that
 * they share no bit; each call refuses the other's flags with
 * `PNJ2K_INVALID_ARGUMENT`.
 */
#define PNJ2K_ENCODE_REVERSIBLE (1 << 16)

/**
 * `pnj2k_encode_params.flags`: the image's rows run bottom to top, as
 * OpenGL's do. Not `PNJ2K_FLIP_ROWS`, the decode flag, which an encode
 * refuses.
 */
#define PNJ2K_ENCODE_FLIP_ROWS (1 << 17)

/**
 * `pnj2k_encode_params.flags`: every packet's length in the tile-part
 * header (PLT).
 */
#define PNJ2K_ENCODE_PACKET_LENGTHS (1 << 18)

/**
 * `pnj2k_encode_params.flags`: the colour of fully transparent pixels
 * filled smoothly from their neighbours before coding.
 */
#define PNJ2K_ENCODE_FILL_TRANSPARENT (1 << 19)

/**
 * `pnj2k_encode_params.flags`: no quality cap; every layer filled to its
 * size.
 */
#define PNJ2K_ENCODE_NO_QUALITY_CAP (1 << 20)

/**
 * An interleaved pixel format, for `pnj2k_decode_params.format` and
 * `pnj2k_image.format`.
 */
typedef enum pnj2k_pixel_format {
  /**
   * In a request: the format the components suggest. One to four give
   * grey, grey and alpha, RGB or RGBA, 16 bits a channel where any is
   * deeper than 8.
   */
  PNJ2K_FORMAT_AUTO = 0,
  /**
   * One 8-bit channel.
   */
  PNJ2K_FORMAT_GRAY8 = 1,
  /**
   * Two 8-bit channels.
   */
  PNJ2K_FORMAT_GRAY_ALPHA8 = 2,
  /**
   * Three 8-bit channels.
   */
  PNJ2K_FORMAT_RGB8 = 3,
  /**
   * Four 8-bit channels.
   */
  PNJ2K_FORMAT_RGBA8 = 4,
  /**
   * One 16-bit channel, in native byte order.
   */
  PNJ2K_FORMAT_GRAY16 = 5,
  /**
   * Two 16-bit channels.
   */
  PNJ2K_FORMAT_GRAY_ALPHA16 = 6,
  /**
   * Three 16-bit channels.
   */
  PNJ2K_FORMAT_RGB16 = 7,
  /**
   * Four 16-bit channels.
   */
  PNJ2K_FORMAT_RGBA16 = 8,
} pnj2k_pixel_format;

/**
 * How a parse and its decodes treat input that departs from the standard,
 * for `pnj2k_parse_params.mode`.
 */
typedef enum pnj2k_mode {
  /**
   * Decode every conforming codestream, and also work around damage and
   * truncation where the data allows, reporting each as a warning.
   */
  PNJ2K_MODE_LENIENT = 0,
  /**
   * Fail with `PNJ2K_STRICT` where lenient mode would
   * report a warning.
   */
  PNJ2K_MODE_STRICT = 1,
} pnj2k_mode;

/**
 * The order packets follow through a tile, for `pnj2k_info.progression`.
 */
typedef enum pnj2k_progression {
  /**
   * Layer, resolution, component, position.
   */
  PNJ2K_PROGRESSION_LRCP = 0,
  /**
   * Resolution, layer, component, position.
   */
  PNJ2K_PROGRESSION_RLCP = 1,
  /**
   * Resolution, position, component, layer.
   */
  PNJ2K_PROGRESSION_RPCL = 2,
  /**
   * Position, component, resolution, layer.
   */
  PNJ2K_PROGRESSION_PCRL = 3,
  /**
   * Component, position, resolution, layer.
   */
  PNJ2K_PROGRESSION_CPRL = 4,
} pnj2k_progression;

/**
 * The type of a plane's samples, for `pnj2k_plane.sample_type`.
 */
typedef enum pnj2k_sample_type {
  /**
   * `int32_t`: integer samples of components up to 31 bits.
   */
  PNJ2K_SAMPLES_I32 = 0,
  /**
   * `int64_t`: integer samples of deeper components.
   */
  PNJ2K_SAMPLES_I64 = 1,
  /**
   * `float`: unrounded, unclamped samples of components up to 16 bits,
   * where the request asked for `PNJ2K_FLOAT_PLANES`.
   */
  PNJ2K_SAMPLES_F32 = 2,
  /**
   * `double`: unrounded, unclamped samples of deeper components.
   */
  PNJ2K_SAMPLES_F64 = 3,
} pnj2k_sample_type;

/**
 * What a parse or decode worked around, for `pnj2k_warning.kind`.
 *
 * Offsets count bytes from the start of the data, a JP2 file's boxes
 * included.
 */
typedef enum pnj2k_warning_kind {
  /**
   * A kind this header does not know; the message describes it.
   */
  PNJ2K_WARNING_OTHER = 0,
  /**
   * The data ends before the codestream does. A prefix of a file decodes
   * to what its whole packets give.
   */
  PNJ2K_WARNING_TRUNCATED = 1,
  /**
   * Bytes follow the EOC marker, at `offset`. They are ignored.
   */
  PNJ2K_WARNING_TRAILING_DATA = 2,
  /**
   * The tile-part at `offset` claims more bytes than the data holds.
   */
  PNJ2K_WARNING_LENGTH_PAST_END = 3,
  /**
   * The tile-part at `offset` has a length that does not end on a
   * marker; it runs to the next one.
   */
  PNJ2K_WARNING_LENGTH_MISMATCH = 4,
  /**
   * A marker segment the decoder does not know, `code` at `offset`, was
   * skipped.
   */
  PNJ2K_WARNING_UNKNOWN_MARKER = 5,
  /**
   * The marker segment `code` at `offset` runs past the end of its
   * header or of the data.
   */
  PNJ2K_WARNING_SEGMENT_OVERRUN = 6,
  /**
   * The main header marker segment `code` at `offset` has a length that
   * does not end on a marker.
   */
  PNJ2K_WARNING_BAD_SEGMENT_LENGTH = 7,
  /**
   * The marker `code` at `offset` is not allowed there, and is ignored.
   */
  PNJ2K_WARNING_MISPLACED_MARKER = 8,
  /**
   * The tile-part at `offset` names a tile the image does not have.
   */
  PNJ2K_WARNING_BAD_TILE_INDEX = 9,
  /**
   * A damaged packet header in `tile`; the rest of its tile-part is not
   * read.
   */
  PNJ2K_WARNING_BAD_PACKET_HEADER = 10,
  /**
   * An EPH marker the coding style promises is missing in `tile`.
   */
  PNJ2K_WARNING_MISSING_EPH = 11,
  /**
   * A code-block's data in `tile` holds a marker; its data ends there.
   */
  PNJ2K_WARNING_MARKER_IN_CODE_BLOCK = 12,
  /**
   * A code-block in `tile` has more coding passes than its bit-planes
   * allow.
   */
  PNJ2K_WARNING_TOO_MANY_PASSES = 13,
  /**
   * A segmentation symbol in `tile` decoded wrong, so a code-block's data
   * is damaged.
   */
  PNJ2K_WARNING_BAD_SEGMENTATION_SYMBOL = 14,
  /**
   * The colour transform could not be applied to `tile`.
   */
  PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED = 15,
} pnj2k_warning_kind;

/**
 * What a texture holds, for `pnj2k_encode_params.content`.
 */
typedef enum pnj2k_content {
  /**
   * Colour: base colour, emissive, any ordinary image. The first three
   * components are coded through the colour transform.
   */
  PNJ2K_CONTENT_COLOUR = 0,
  /**
   * Data packed into channels: metallic and roughness, masks. No colour
   * transform, and every component weighs the same.
   */
  PNJ2K_CONTENT_DATA = 1,
  /**
   * A normal map: resized with its vectors renormalised, coded as data,
   * and losslessly with whichever colour transform gives less.
   */
  PNJ2K_CONTENT_NORMAL = 2,
} pnj2k_content;

/**
 * How errors are weighted when deciding what each layer holds, for
 * `pnj2k_encode_params.weighting`.
 */
typedef enum pnj2k_weighting {
  /**
   * The library's default.
   */
  PNJ2K_WEIGHTING_DEFAULT = 0,
  /**
   * Plain squared error in the image.
   */
  PNJ2K_WEIGHTING_OFF = 1,
  /**
   * Colour textures' chroma weighted down.
   */
  PNJ2K_WEIGHTING_CHROMA = 2,
  /**
   * Luminance and chroma weighted by T.800 Annex J's contrast sensitivity
   * weights for texels seen at `pnj2k_encode_params.pixels_per_degree` to
   * a degree.
   */
  PNJ2K_WEIGHTING_DISTANCE = 3,
} pnj2k_weighting;

/**
 * A token that cancels the decodes given it, from any thread.
 */
typedef struct pnj2k_cancel pnj2k_cancel;

/**
 * A parsed codestream: its headers, and where its packet data lies.
 *
 * It holds no reference to the data: each call is handed the data again,
 * the same bytes or a longer prefix of them, so that a buffer that grows
 * as bytes arrive can move between calls. Any number of threads may decode
 * from one codestream at once; extending it needs it alone.
 */
typedef struct pnj2k_codestream pnj2k_codestream;

/**
 * A decoder: the working memory decodes reuse, the allocator for what it
 * hands out, and what its last call reported.
 *
 * A program makes one for each thread that decodes. It is used by one
 * thread at a time.
 */
typedef struct pnj2k_decoder pnj2k_decoder;

/**
 * An encoder: the working memory encodes reuse, the allocator for the
 * bytes it hands out, and the last call's failure.
 *
 * A program makes one for each thread that encodes. It is used by one
 * thread at a time.
 */
typedef struct pnj2k_encoder pnj2k_encoder;

/**
 * The planes of a decode: one a component, at its own size, precision and
 * signedness.
 */
typedef struct pnj2k_planes pnj2k_planes;

/**
 * What a call did: `PNJ2K_OK`, or why it failed.
 *
 * A `uint32_t` rather than an enumeration, so that a program never holds
 * a value outside an enumeration's range: the `PNJ2K_*` status constants
 * name the values, and a later version may add more, which
 * `pnj2k_status_message` describes as an unknown status.
 */
typedef uint32_t pnj2k_status;

/**
 * What a codestream's main header says.
 */
typedef struct pnj2k_info {
  /**
   * `sizeof(pnj2k_info)`.
   */
  size_t struct_size;
  /**
   * Image width: the reference grid's width less the image offset.
   */
  uint32_t width;
  /**
   * Image height.
   */
  uint32_t height;
  /**
   * Horizontal offset of the image on the reference grid.
   */
  uint32_t x_offset;
  /**
   * Vertical offset of the image on the reference grid.
   */
  uint32_t y_offset;
  /**
   * Number of components.
   */
  uint32_t components;
  /**
   * The largest component precision, in bits.
   */
  uint32_t precision;
  /**
   * Nominal tile width.
   */
  uint32_t tile_width;
  /**
   * Nominal tile height.
   */
  uint32_t tile_height;
  /**
   * Number of tiles.
   */
  uint32_t tiles;
  /**
   * Decomposition levels in the main header's coding style. Tiles and
   * components may override it.
   */
  uint32_t levels;
  /**
   * The most levels a decode can discard: from a parsed codestream, the
   * fewest any tile-component has; from a probe, which reads only the
   * main header's coding style, `levels`.
   */
  uint32_t max_reduce;
  /**
   * Quality layers.
   */
  uint32_t layers;
  /**
   * A `pnj2k_progression`: the main header's progression order.
   */
  uint32_t progression;
  /**
   * Nominal code-block width.
   */
  uint32_t code_block_width;
  /**
   * Nominal code-block height.
   */
  uint32_t code_block_height;
  /**
   * The capabilities field (Rsiz): 0 for unrestricted Part 1, 1 and 2 for
   * Profiles 0 and 1, other values for later profiles.
   */
  uint32_t profile;
  /**
   * Whether any component is signed.
   */
  bool is_signed;
  /**
   * Whether any component is subsampled.
   */
  bool subsampled;
  /**
   * Whether the main header's wavelet is the reversible 5/3.
   */
  bool reversible;
  /**
   * Whether the main header asks for a colour transform on the first
   * three components.
   */
  bool colour_transform;
  /**
   * Whether the data is a JP2 file rather than a raw codestream.
   */
  bool jp2;
  /**
   * Written zero; reserved for later fields.
   */
  uint8_t reserved[3];
} pnj2k_info;

/**
 * How to parse a codestream: its mode and the largest image it may
 * describe. All zeros are the defaults: lenient, and any image up to 65535
 * samples a side with decodes of up to 1 GiB.
 */
typedef struct pnj2k_parse_params {
  /**
   * `sizeof(pnj2k_parse_params)`.
   */
  size_t struct_size;
  /**
   * The most samples on the reference grid, width times height; 0 for
   * the default.
   */
  uint64_t max_area;
  /**
   * The most code-blocks, and the most precincts, in one tile; 0 for the
   * default.
   */
  uint64_t max_code_blocks;
  /**
   * The most memory a decode may take for samples, in bytes; 0 for the
   * default.
   */
  uint64_t max_decoded_bytes;
  /**
   * A `pnj2k_mode`.
   */
  uint32_t mode;
  /**
   * The widest image, in samples on the reference grid; 0 for the
   * default.
   */
  uint32_t max_width;
  /**
   * The tallest image; 0 for the default.
   */
  uint32_t max_height;
  /**
   * The most components; 0 for the default.
   */
  uint32_t max_components;
  /**
   * The most tiles; 0 for the default.
   */
  uint32_t max_tiles;
  /**
   * Must be zero; reserved for a later field.
   */
  uint32_t reserved;
} pnj2k_parse_params;

/**
 * One component as the SIZ marker segment describes it.
 */
typedef struct pnj2k_component {
  /**
   * `sizeof(pnj2k_component)`.
   */
  size_t struct_size;
  /**
   * Bits a sample, 1 to 38.
   */
  uint32_t precision;
  /**
   * Horizontal subsampling: one sample every `dx` reference grid points.
   */
  uint32_t dx;
  /**
   * Vertical subsampling.
   */
  uint32_t dy;
  /**
   * Whether samples are signed.
   */
  bool is_signed;
  /**
   * Written zero; reserved for later fields.
   */
  uint8_t reserved[3];
} pnj2k_component;

/**
 * A comment (COM) marker segment.
 */
typedef struct pnj2k_comment {
  /**
   * `sizeof(pnj2k_comment)`.
   */
  size_t struct_size;
  /**
   * The comment's bytes, valid until the codestream is extended or
   * freed; not terminated.
   */
  const uint8_t *data;
  /**
   * The number of bytes.
   */
  size_t len;
  /**
   * 0 for binary data, 1 for ISO/IEC 8859-15 text.
   */
  uint32_t registration;
  /**
   * Written zero; reserved for a later field.
   */
  uint32_t reserved;
} pnj2k_comment;

/**
 * How much of a codestream some data holds: for each number of discarded
 * levels, the quality layers whose packets are wholly present for the
 * resolutions such a decode needs.
 */
typedef struct pnj2k_reach {
  /**
   * `sizeof(pnj2k_reach)`.
   */
  size_t struct_size;
  /**
   * How many entries of `layers` mean anything: a decode can discard
   * fewer levels than this.
   */
  uint32_t levels;
  /**
   * Whether every packet of every tile was wholly present.
   */
  bool complete;
  /**
   * Written zero; reserved for a later field.
   */
  uint8_t reserved;
  /**
   * Complete layers for a decode that discards each number of levels.
   */
  uint16_t layers[PNJ2K_REACH_LEVELS];
} pnj2k_reach;

/**
 * What to decode, and into what. All zeros are the defaults: the whole
 * image, every component, at full resolution, in the format the components
 * suggest, top row first.
 */
typedef struct pnj2k_decode_params {
  /**
   * `sizeof(pnj2k_decode_params)`.
   */
  size_t struct_size;
  /**
   * How `pnj2k_decode` and
   * `pnj2k_decode_planes` parse the data;
   * NULL for the defaults. A codestream's decodes keep its own.
   */
  const struct pnj2k_parse_params *parse;
  /**
   * A token that, once raised, ends the decode with
   * `PNJ2K_CANCELLED`; NULL for none. It is checked
   * between code-blocks and between transform levels.
   */
  const struct pnj2k_cancel *cancel;
  /**
   * Resolution levels to discard: each side is halved that many times,
   * rounding up.
   */
  uint32_t reduce;
  /**
   * The first component to decode.
   */
  uint32_t first_component;
  /**
   * How many components to decode; 0 for every one from
   * `first_component`. Components a colour transform joins to them are
   * decoded as well, but not output.
   */
  uint32_t component_count;
  /**
   * A `pnj2k_pixel_format`; `PNJ2K_FORMAT_AUTO`
   * for the one the components suggest.
   */
  uint32_t format;
  /**
   * `PNJ2K_FLIP_ROWS`, `PNJ2K_FIXED_POINT` and
   * `PNJ2K_FLOAT_PLANES`, or'd.
   */
  uint32_t flags;
  /**
   * The most quality layers to decode; 0 for all.
   */
  uint32_t layers;
} pnj2k_decode_params;

/**
 * Frees memory the matching allocation function returned, given the size
 * and alignment it was asked for.
 */
typedef void (*pnj2k_free_fn)(void *user, void *ptr, size_t size, size_t align);

/**
 * An image's pixels: rows of interleaved samples `stride` bytes apart.
 *
 * To decode into a buffer of its own, the caller sets `pixels`, `size` and,
 * unless rows are packed, `stride`. To have the decoder allocate the
 * pixels, it leaves `pixels` NULL, and frees them with
 * `pnj2k_image_free`.
 */
typedef struct pnj2k_image {
  /**
   * `sizeof(pnj2k_image)`.
   */
  size_t struct_size;
  /**
   * The first row's first sample, aligned to 2 for a 16-bit format; NULL
   * on input for the decoder to allocate the pixels.
   */
  uint8_t *pixels;
  /**
   * The size in bytes of the buffer at `pixels`: on input, the caller's
   * buffer's, which a decode into it leaves; after a decode that
   * allocated the pixels, the bytes the image takes; after
   * `pnj2k_codestream_image_info`, the bytes a decode of the same
   * parameters needs, for the caller to allocate. `pnj2k_image_free`
   * never reads it: it frees `capacity` bytes.
   */
  size_t size;
  /**
   * Bytes from one row to the next, even for a 16-bit format; 0 on input
   * for rows packed together.
   */
  size_t stride;
  /**
   * Width in pixels.
   */
  uint32_t width;
  /**
   * Height in pixels.
   */
  uint32_t height;
  /**
   * The `pnj2k_pixel_format` written.
   */
  uint32_t format;
  /**
   * Must be zero, and is written zero; reserved for a later field.
   */
  uint32_t reserved;
  /**
   * Where the decoder allocated `pixels`, the function that frees them,
   * which `pnj2k_image_free` calls; NULL where the pixels are the
   * caller's. A decode or resize refuses an image whose `pixels` and
   * `release` are both set, with `PNJ2K_INVALID_ARGUMENT`, until
   * `pnj2k_image_free` frees them.
   */
  pnj2k_free_fn release;
  /**
   * The value `release` takes first.
   */
  void *release_user;
  /**
   * The library's: where the decoder allocated `pixels`, the size of the
   * allocation, which `pnj2k_image_free` gives `release`; 0 otherwise.
   * No call but a decode and `pnj2k_image_free` changes it, and the
   * caller leaves it as they wrote it.
   */
  size_t capacity;
} pnj2k_image;

/**
 * Allocates `size` bytes aligned to `align`, a power of two, or returns
 * NULL.
 */
typedef void *(*pnj2k_alloc_fn)(void *user, size_t size, size_t align);

/**
 * Where a decoder takes the memory it hands to the caller: the pixels of
 * an image it allocates and the samples of planes.
 *
 * Its working memory comes from the system allocator.
 */
typedef struct pnj2k_allocator {
  /**
   * `sizeof(pnj2k_allocator)`.
   */
  size_t struct_size;
  /**
   * Allocates; must not be NULL.
   */
  pnj2k_alloc_fn allocate;
  /**
   * Frees; must not be NULL.
   */
  pnj2k_free_fn deallocate;
  /**
   * Passed to both.
   */
  void *user;
} pnj2k_allocator;

/**
 * Something a parse or decode worked around.
 */
typedef struct pnj2k_warning {
  /**
   * `sizeof(pnj2k_warning)`.
   */
  size_t struct_size;
  /**
   * A description, valid until the next call that takes the decoder.
   */
  const char *message;
  /**
   * The byte offset the kind describes; 0 where it has none.
   */
  uint64_t offset;
  /**
   * A `pnj2k_warning_kind`.
   */
  uint32_t kind;
  /**
   * The marker code the kind describes, 0xFF00 to 0xFFFF; 0 where it has
   * none.
   */
  uint32_t code;
  /**
   * The tile the kind describes; 0 where it has none.
   */
  uint32_t tile;
  /**
   * Written zero; reserved for a later field.
   */
  uint32_t reserved;
} pnj2k_warning;

/**
 * One component's samples, at its own size, precision and signedness.
 */
typedef struct pnj2k_plane {
  /**
   * `sizeof(pnj2k_plane)`.
   */
  size_t struct_size;
  /**
   * The first row's first sample, of `sample_type`;
   * NULL where the plane is empty. Valid until the planes are freed.
   */
  const void *samples;
  /**
   * Bytes from one row to the next.
   */
  size_t stride;
  /**
   * Width in samples.
   */
  uint32_t width;
  /**
   * Height in samples.
   */
  uint32_t height;
  /**
   * Where the plane starts on the component's own grid, at the
   * resolution decoded.
   */
  uint32_t x0;
  /**
   * Where the plane starts vertically.
   */
  uint32_t y0;
  /**
   * Bits a sample.
   */
  uint32_t precision;
  /**
   * A `pnj2k_sample_type`.
   */
  uint32_t sample_type;
  /**
   * Whether samples are signed.
   */
  bool is_signed;
  /**
   * Written zero; reserved for later fields.
   */
  uint8_t reserved[7];
} pnj2k_plane;

/**
 * An image to encode: rows of interleaved 8-bit samples.
 */
typedef struct pnj2k_source {
  /**
   * `sizeof(pnj2k_source)`.
   */
  size_t struct_size;
  /**
   * The first row's first sample.
   */
  const uint8_t *pixels;
  /**
   * The buffer's size in bytes.
   */
  size_t size;
  /**
   * Bytes from one row to the next; 0 for rows packed together.
   */
  size_t stride;
  /**
   * Width in pixels.
   */
  uint32_t width;
  /**
   * Height in pixels.
   */
  uint32_t height;
  /**
   * Interleaved channels, 1 to 16.
   */
  uint32_t channels;
  /**
   * Must be zero; reserved for a later field.
   */
  uint32_t reserved;
} pnj2k_source;

/**
 * How to encode. All zeros but `struct_size` are Second Life's upload
 * profile with the defaults: lossy colour, layers of 600 and 2000 bytes
 * and four times more up to an eighth of the raw image, no comment.
 */
typedef struct pnj2k_encode_params {
  /**
   * `sizeof(pnj2k_encode_params)`.
   */
  size_t struct_size;
  /**
   * The text of a comment (COM) marker segment, NUL-terminated; NULL for
   * none.
   */
  const char *comment;
  /**
   * `PNJ2K_ENCODE_REVERSIBLE`, `PNJ2K_ENCODE_FLIP_ROWS`,
   * `PNJ2K_ENCODE_PACKET_LENGTHS`, `PNJ2K_ENCODE_FILL_TRANSPARENT` and
   * `PNJ2K_ENCODE_NO_QUALITY_CAP`, or'd.
   */
  uint32_t flags;
  /**
   * A `pnj2k_content`.
   */
  uint32_t content;
  /**
   * A `pnj2k_weighting`.
   */
  uint32_t weighting;
  /**
   * Texels a degree of view, for `PNJ2K_WEIGHTING_DISTANCE`.
   */
  float pixels_per_degree;
  /**
   * The size to resize the image to before coding; 0 and 0 to keep it.
   */
  uint32_t resize_width;
  /**
   * See `resize_width`.
   */
  uint32_t resize_height;
  /**
   * The last lossy layer's size as a fraction of the raw image's bytes,
   * above 0 and at most 1; 0 for an eighth. Any other value is
   * `PNJ2K_INVALID_ARGUMENT`.
   */
  float rate;
  /**
   * The mean squared error per sample past which no more passes are
   * added, in 8-bit code values; 0 for the default.
   */
  float quality_cap;
} pnj2k_encode_params;

/**
 * Bytes an encode made, in memory from the encoder's allocator, freed with
 * `pnj2k_buffer_free`.
 */
typedef struct pnj2k_buffer {
  /**
   * `sizeof(pnj2k_buffer)`.
   */
  size_t struct_size;
  /**
   * The bytes; NULL where there are none.
   */
  uint8_t *data;
  /**
   * The number of bytes.
   */
  size_t len;
  /**
   * The size allocated.
   */
  size_t capacity;
  /**
   * The function that frees `data`, which `pnj2k_buffer_free` calls.
   */
  pnj2k_free_fn release;
  /**
   * The value `release` takes first.
   */
  void *release_user;
} pnj2k_buffer;

/**
 * It succeeded.
 */
#define PNJ2K_OK 0

/**
 * The data is neither a JPEG 2000 codestream nor a JP2 file.
 */
#define PNJ2K_NOT_JPEG2000 1

/**
 * The data ends inside the main header, so there is nothing to decode.
 */
#define PNJ2K_TRUNCATED 2

/**
 * A header holds a value the standard does not allow.
 */
#define PNJ2K_INVALID_DATA 3

/**
 * The codestream needs something outside Part 1, or outside what pnj2k
 * decodes.
 */
#define PNJ2K_UNSUPPORTED 4

/**
 * The image is larger than the limits allow.
 */
#define PNJ2K_LIMIT_EXCEEDED 5

/**
 * The request cannot be met for this codestream: components it does not
 * have, more levels discarded than it has, a pixel format that does not
 * fit them.
 */
#define PNJ2K_INVALID_REQUEST 6

/**
 * The data is not the data the codestream was parsed from, or a longer
 * prefix of it.
 */
#define PNJ2K_DATA_MISMATCH 7

/**
 * Strict mode met something lenient mode works around.
 */
#define PNJ2K_STRICT 8

/**
 * The cancellation token was raised.
 */
#define PNJ2K_CANCELLED 9

/**
 * An argument is wrong: a NULL pointer, a `struct_size` this library does
 * not take, a value outside its enumeration, unknown flags.
 */
#define PNJ2K_INVALID_ARGUMENT 10

/**
 * The caller's buffer is smaller than the image, or its stride shorter
 * than a row.
 */
#define PNJ2K_BUFFER_TOO_SMALL 11

/**
 * The caller's allocator returned NULL.
 */
#define PNJ2K_OUT_OF_MEMORY 12

/**
 * A bug in pnj2k: a panic, caught at the boundary. The decoder it
 * happened in has been reset and can be used again.
 */
#define PNJ2K_INTERNAL 13

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Returns the ABI version this library was built with.
 *
 * A program compares it with the `PNJ2K_ABI_VERSION` its header defines,
 * and refuses to use a library built for another.
 */
uint32_t pnj2k_abi_version(void);

/**
 * Returns the library's version, `major.minor.patch`, as a static string.
 */
const char *pnj2k_version(void);

/**
 * Reads the size, components, levels and layers of a codestream or JP2
 * file from its main header, without allocating and without decoding.
 * Only the main header is read, up to its coding style (COD) marker
 * segment, so a prefix holding that much is enough.
 *
 * # Safety
 *
 * `data` points to `len` readable bytes, or is NULL with `len` 0; `info`
 * is NULL or points to a `pnj2k_info` whose `struct_size` is set.
 */
pnj2k_status pnj2k_probe(const uint8_t *data, size_t len, struct pnj2k_info *info);

/**
 * Parses a raw codestream or a JP2 file: the main header, and where each
 * tile-part's packets lie. `params` may be NULL for lenient mode and the
 * default limits, which its decodes keep. `*out` is set to the codestream,
 * or NULL on failure; free it with `pnj2k_codestream_free`.
 *
 * `dec` keeps the failure's message and the parse's warnings.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`
 * that no other thread is using; `data` points to `len` readable bytes, or
 * is NULL with `len` 0; `params` is NULL or points to a
 * `pnj2k_parse_params` whose `struct_size` is set; `out` is NULL or
 * points to a writable `pnj2k_codestream*`.
 */
pnj2k_status pnj2k_codestream_parse(struct pnj2k_decoder *dec,
                                    const uint8_t *data,
                                    size_t len,
                                    const struct pnj2k_parse_params *params,
                                    struct pnj2k_codestream **out);

/**
 * Frees a codestream. NULL is ignored.
 *
 * # Safety
 *
 * `cs` is NULL or a codestream from `pnj2k_codestream_parse` that no
 * thread is using, not used again.
 */
void pnj2k_codestream_free(struct pnj2k_codestream *cs);

/**
 * Takes a longer prefix of the same data: the headers it adds are parsed,
 * and every tile's packets are read, carrying on from where the last call
 * stopped. Decodes and reaches given exactly this data then use the
 * packets read here. On failure the codestream is still the one parsed
 * before, though its decodes may read its packets again.
 *
 * Fails with `PNJ2K_DATA_MISMATCH` where `data` is shorter
 * than the data already parsed or its main header differs. The data must
 * be the same file: a different one with the same main header is not
 * detected.
 *
 * # Safety
 *
 * As `pnj2k_codestream_parse`, `cs` a codestream from it that no other
 * thread is using.
 */
pnj2k_status pnj2k_codestream_extend(struct pnj2k_decoder *dec,
                                     struct pnj2k_codestream *cs,
                                     const uint8_t *data,
                                     size_t len);

/**
 * Fills `out` with what the codestream's main header says, and in
 * `max_reduce` the most levels a decode of it can discard.
 *
 * # Safety
 *
 * `cs` is NULL or a codestream from `pnj2k_codestream_parse`, not yet
 * freed, that no thread is extending; `out` is NULL or points to a
 * `pnj2k_info` whose `struct_size` is set.
 */
pnj2k_status pnj2k_codestream_info(const struct pnj2k_codestream *cs, struct pnj2k_info *out);

/**
 * Fills `out` with component `index` as the SIZ marker segment describes
 * it.
 *
 * # Safety
 *
 * As `pnj2k_codestream_info`, `out` NULL or pointing to a
 * `pnj2k_component` whose `struct_size` is set.
 */
pnj2k_status pnj2k_codestream_component(const struct pnj2k_codestream *cs,
                                        size_t index,
                                        struct pnj2k_component *out);

/**
 * The number of comment (COM) marker segments; 0 for NULL.
 *
 * # Safety
 *
 * `cs` is NULL or a codestream from `pnj2k_codestream_parse`, not yet
 * freed, that no thread is extending.
 */
size_t pnj2k_codestream_comment_count(const struct pnj2k_codestream *cs);

/**
 * Fills `out` with comment `index`, the main header's first.
 *
 * # Safety
 *
 * As `pnj2k_codestream_info`, `out` NULL or pointing to a
 * `pnj2k_comment` whose `struct_size` is set.
 */
pnj2k_status pnj2k_codestream_comment(const struct pnj2k_codestream *cs,
                                      size_t index,
                                      struct pnj2k_comment *out);

/**
 * Fills `out` with how much of the codestream `data` holds, without
 * decoding: for each number of discarded levels, the quality layers whose
 * packets are wholly present. A decode of the same data reports the same.
 *
 * # Safety
 *
 * As `pnj2k_codestream_parse`, `cs` a codestream from it, not yet freed,
 * that no thread is extending, and `out` NULL or pointing to a
 * `pnj2k_reach` whose `struct_size` is set.
 */
pnj2k_status pnj2k_codestream_reach(struct pnj2k_decoder *dec,
                                    const struct pnj2k_codestream *cs,
                                    const uint8_t *data,
                                    size_t len,
                                    struct pnj2k_reach *out);

/**
 * Fills `out`'s width, height, format, stride and size as a decode of
 * `params` would, without decoding: `size` is the bytes a buffer of
 * `stride` bytes a row needs, `stride` packed where it was 0. `out`'s
 * pixels are left alone.
 *
 * # Safety
 *
 * As `pnj2k_codestream_reach`, with `params` NULL or pointing to a
 * `pnj2k_decode_params` whose `struct_size` is set and whose pointers are
 * NULL or valid, and `out` NULL or pointing to a `pnj2k_image` whose
 * `struct_size` is set.
 */
pnj2k_status pnj2k_codestream_image_info(struct pnj2k_decoder *dec,
                                         const struct pnj2k_codestream *cs,
                                         const struct pnj2k_decode_params *params,
                                         struct pnj2k_image *out);

/**
 * Decodes the codestream from `data`, the data it was parsed from or a
 * longer prefix of it, into `out`, as `pnj2k_decode`
 * does. `params->parse` is ignored: the codestream's mode and limits hold.
 *
 * # Safety
 *
 * As `pnj2k_decode`, `cs` a codestream from
 * `pnj2k_codestream_parse`, not yet freed, that no thread is extending.
 */
pnj2k_status pnj2k_codestream_decode(struct pnj2k_decoder *dec,
                                     const struct pnj2k_codestream *cs,
                                     const uint8_t *data,
                                     size_t len,
                                     const struct pnj2k_decode_params *params,
                                     struct pnj2k_image *out);

/**
 * Decodes the codestream from `data` into planes, as
 * `pnj2k_decode_planes` does.
 * `params->parse` is ignored.
 *
 * # Safety
 *
 * As `pnj2k_decode_planes`, `cs` a
 * codestream from `pnj2k_codestream_parse`, not yet freed, that no
 * thread is extending.
 */
pnj2k_status pnj2k_codestream_decode_planes(struct pnj2k_decoder *dec,
                                            const struct pnj2k_codestream *cs,
                                            const uint8_t *data,
                                            size_t len,
                                            const struct pnj2k_decode_params *params,
                                            struct pnj2k_planes **out);

/**
 * Makes a decoder. `alloc`, which may be NULL for the system allocator,
 * provides the memory the decoder hands to the caller: the pixels of
 * images it allocates and the samples of planes. The decoder keeps a copy
 * of it.
 *
 * Returns NULL where `alloc` is malformed (a wrong `struct_size`, either
 * function NULL).
 *
 * # Safety
 *
 * `alloc` is NULL or points to a `pnj2k_allocator` whose functions follow
 * its contract for as long as the decoder and what it allocated live.
 */
struct pnj2k_decoder *pnj2k_decoder_new(const struct pnj2k_allocator *alloc);

/**
 * Frees a decoder. Images and planes it decoded stay valid. NULL is
 * ignored.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`, not used again.
 */
void pnj2k_decoder_free(struct pnj2k_decoder *dec);

/**
 * The message of the last call on `dec` that failed, or an empty string
 * after one that succeeded. It is valid until the next parse, extend,
 * reach, image-info or decode on `dec`, or its free. For NULL, the static
 * string "the decoder is NULL": the failure of a call given a NULL
 * decoder.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`.
 */
const char *pnj2k_decoder_last_error(const struct pnj2k_decoder *dec);

/**
 * A static description of a `pnj2k_status`; `pnj2k_decoder_last_error`
 * gives the details of a failure.
 */
const char *pnj2k_status_message(uint32_t status);

/**
 * How many warnings the last successful parse, extension or decode on
 * `dec` reported: what lenient mode worked around. 0 for NULL.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`.
 */
size_t pnj2k_decoder_warning_count(const struct pnj2k_decoder *dec);

/**
 * Fills `out` with warning `index` of the last successful call on `dec`.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`; `out` is NULL or
 * points to a `pnj2k_warning` whose `struct_size` is set.
 */
pnj2k_status pnj2k_decoder_warning(const struct pnj2k_decoder *dec,
                                   size_t index,
                                   struct pnj2k_warning *out);

/**
 * Fills `out` with the reach of the last successful decode, or reach, on
 * `dec`. Fails with `PNJ2K_INVALID_ARGUMENT` where its last
 * call was neither.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new`; `out` is NULL or
 * points to a `pnj2k_reach` whose `struct_size` is set.
 */
pnj2k_status pnj2k_decoder_reach(const struct pnj2k_decoder *dec, struct pnj2k_reach *out);

/**
 * Makes a cancellation token, lowered. Returns NULL only where memory runs
 * out.
 */
struct pnj2k_cancel *pnj2k_cancel_new(void);

/**
 * Raises `token`: decodes given it end with
 * `PNJ2K_CANCELLED` at their next check. Any thread may
 * call it while they run. NULL is ignored.
 *
 * # Safety
 *
 * `token` is NULL or a token from `pnj2k_cancel_new`.
 */
void pnj2k_cancel_raise(const struct pnj2k_cancel *token);

/**
 * Lowers `token`, for decodes that follow. NULL is ignored.
 *
 * # Safety
 *
 * `token` is NULL or a token from `pnj2k_cancel_new`.
 */
void pnj2k_cancel_reset(const struct pnj2k_cancel *token);

/**
 * Whether `token` is raised; false for NULL.
 *
 * # Safety
 *
 * `token` is NULL or a token from `pnj2k_cancel_new`.
 */
bool pnj2k_cancel_is_raised(const struct pnj2k_cancel *token);

/**
 * Frees a token. NULL is ignored.
 *
 * # Safety
 *
 * `token` is NULL or a token from `pnj2k_cancel_new` that no decode is
 * using, not used again.
 */
void pnj2k_cancel_free(struct pnj2k_cancel *token);

/**
 * Parses `data` and decodes it into `out` in one call: as
 * `pnj2k_codestream_parse` with
 * `params->parse`, then
 * `pnj2k_codestream_decode`.
 *
 * `params` may be NULL for the defaults: the whole image, every component,
 * at full resolution, in the format its components suggest.
 *
 * To decode into a buffer of its own, the caller sets `out->pixels`,
 * `out->size` and, unless rows are packed, `out->stride`. With
 * `out->pixels` NULL, the decoder allocates the pixels from its allocator,
 * and `pnj2k_image_free` frees them. The decode sets `out`'s width,
 * height, format and stride.
 *
 * # Safety
 *
 * `dec` is NULL or a decoder from `pnj2k_decoder_new` that no other
 * thread is using; `data` points to `len` readable bytes, or is NULL with
 * `len` 0; `params` is NULL or points to a `pnj2k_decode_params` whose
 * `struct_size` is set and whose pointers are NULL or valid; `out` is NULL
 * or points to a `pnj2k_image` whose `struct_size` is set, and whose
 * `pixels` are NULL or `size` writable bytes nothing else uses during the
 * call.
 */
pnj2k_status pnj2k_decode(struct pnj2k_decoder *dec,
                          const uint8_t *data,
                          size_t len,
                          const struct pnj2k_decode_params *params,
                          struct pnj2k_image *out);

/**
 * Frees the pixels a decode allocated, `capacity` bytes, through the
 * function in `image->release`, and clears `pixels`, `size`, `capacity`,
 * `release` and `release_user`. Pixels in the caller's own buffer are
 * left alone, and only `release` and `release_user` cleared. NULL is
 * ignored.
 *
 * # Safety
 *
 * `image` is NULL or points to a `pnj2k_image` a decode filled in, its
 * pixels not used again.
 */
void pnj2k_image_free(struct pnj2k_image *image);

/**
 * Parses `data` and decodes it into planes in one call, one a component
 * at its own size, precision and signedness: exact output for any Part 1
 * image. `*out` is set to the planes, or NULL on failure; free them with
 * `pnj2k_planes_free`.
 *
 * # Safety
 *
 * As `pnj2k_decode`, `out` NULL or pointing to a writable
 * `pnj2k_planes*`.
 */
pnj2k_status pnj2k_decode_planes(struct pnj2k_decoder *dec,
                                 const uint8_t *data,
                                 size_t len,
                                 const struct pnj2k_decode_params *params,
                                 struct pnj2k_planes **out);

/**
 * The number of planes; 0 for NULL.
 *
 * # Safety
 *
 * `planes` is NULL or planes from a decode, not yet freed.
 */
size_t pnj2k_planes_count(const struct pnj2k_planes *planes);

/**
 * Fills `out` with plane `index`.
 *
 * # Safety
 *
 * `planes` is NULL or planes from a decode, not yet freed; `out` is NULL
 * or points to a `pnj2k_plane` whose `struct_size` is set.
 */
pnj2k_status pnj2k_planes_get(const struct pnj2k_planes *planes,
                              size_t index,
                              struct pnj2k_plane *out);

/**
 * Frees planes and their samples. NULL is ignored.
 *
 * # Safety
 *
 * `planes` is NULL or planes from a decode, not used again.
 */
void pnj2k_planes_free(struct pnj2k_planes *planes);

/**
 * Makes an encoder. `alloc`, which may be NULL for the system allocator,
 * provides the memory of the codestreams it hands to the caller. The
 * encoder keeps a copy of it.
 *
 * Returns NULL where `alloc` is malformed (a wrong `struct_size`, either
 * function NULL).
 *
 * # Safety
 *
 * `alloc` is NULL or points to a `pnj2k_allocator` whose functions follow
 * its contract for as long as the encoder and what it allocated live.
 */
struct pnj2k_encoder *pnj2k_encoder_new(const struct pnj2k_allocator *alloc);

/**
 * Frees an encoder. Codestreams it made stay valid. NULL is ignored.
 *
 * # Safety
 *
 * `enc` is NULL or an encoder from `pnj2k_encoder_new`, not used again.
 */
void pnj2k_encoder_free(struct pnj2k_encoder *enc);

/**
 * The message of the last call on `enc` that failed, or an empty string
 * after one that succeeded. It is valid until the next encode or resize
 * on `enc`, or its free. For NULL, the static string "the encoder is
 * NULL": the failure of a call given a NULL encoder.
 *
 * # Safety
 *
 * `enc` is NULL or an encoder from `pnj2k_encoder_new`.
 */
const char *pnj2k_encoder_last_error(const struct pnj2k_encoder *enc);

/**
 * Encodes the image `image` describes with `params` (NULL for the
 * defaults) and gives the codestream in `out`, in memory from the
 * encoder's allocator that `pnj2k_buffer_free` frees.
 *
 * `out` is checked before anything else. It must not hold the bytes of an
 * earlier encode (`data` and `release` set): that is
 * `PNJ2K_INVALID_ARGUMENT` until `pnj2k_buffer_free` frees them. On
 * failure `out` is unchanged.
 *
 * # Safety
 *
 * `enc` is NULL or an encoder from `pnj2k_encoder_new` that no other
 * thread is using; `image` is NULL or points to a `pnj2k_source` whose
 * `struct_size` is set and whose `pixels` are `size` readable bytes;
 * `params` is NULL or points to a `pnj2k_encode_params` whose
 * `struct_size` is set and whose `comment` is NULL or NUL-terminated; `out`
 * is NULL or points to a `pnj2k_buffer` whose `struct_size` is set.
 */
pnj2k_status pnj2k_encode(struct pnj2k_encoder *enc,
                          const struct pnj2k_source *image,
                          const struct pnj2k_encode_params *params,
                          struct pnj2k_buffer *out);

/**
 * Resizes the image `image` describes to `width` by `height` into the
 * caller's buffer in `out` (`pixels`, `size` and, unless rows are packed,
 * `stride`), as an encode asked to resize does: colour averaged in linear
 * light, normal maps' vectors renormalised, data averaged as it is, by
 * `content`, a `pnj2k_content`. Sets `out`'s width, height and stride, and
 * its format for one to four channels (0 for more). `enc` keeps the
 * failure's message.
 *
 * # Safety
 *
 * `enc` is NULL or an encoder from `pnj2k_encoder_new` that no other
 * thread is using; `image` is NULL or points to a `pnj2k_source` whose
 * `struct_size` is set and whose `pixels` are `size` readable bytes; `out`
 * is NULL or points to a `pnj2k_image` whose `struct_size` is set and whose
 * `pixels` are `size` writable bytes that nothing else uses during the call.
 */
pnj2k_status pnj2k_resize(struct pnj2k_encoder *enc,
                          const struct pnj2k_source *image,
                          uint32_t width,
                          uint32_t height,
                          uint32_t content,
                          struct pnj2k_image *out);

/**
 * Frees the bytes an encode gave, through the function in
 * `buffer->release`, and clears `data`, `len`, `capacity` and `release`.
 * NULL is ignored.
 *
 * # Safety
 *
 * `buffer` is NULL or points to a `pnj2k_buffer` an encode filled in, its
 * bytes not used again.
 */
void pnj2k_buffer_free(struct pnj2k_buffer *buffer);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* PNJ2K_H */
