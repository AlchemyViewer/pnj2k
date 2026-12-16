# The C API

`pnj2k-capi` exposes the decoder, the encoder and the transcoder to C
and C++ programs. It supports probing, parsing, decoding to a caller's
buffer or component planes, warnings, reach and cancellation. The encoder
writes codestreams and JP2 files with Part 1 defaults or the Second Life
upload preset, and the transcoder turns Part 1 codestreams and JP2 files
into HTJ2K codestreams and JPH files.
`crates/pnj2k-capi/include/pnj2k.h` documents every declaration.
This page explains how to use them together, and [Not in the C
API](#not-in-the-c-api) lists what of the Rust API it leaves out.

## Building and linking

    cargo build --package pnj2k-capi --release

writes `target/release/pnj2k_capi.lib` (Windows) or `libpnj2k_capi.a`, the
static library, and the shared library beside it. A static link also needs
the system libraries Rust's standard library uses, which rustc lists for the
platform it targets:

    rustc --crate-type=staticlib --print=native-static-libs --crate-name=empty - < /dev/null

(`< NUL` in place of `< /dev/null` on Windows.)

[cargo-c] installs the library as `pnj2k` with its header and a pkg-config
file, which lists them too:

    cargo cinstall --package pnj2k-capi --release --prefix /usr/local
    cc app.c $(pkg-config --cflags --libs --static pnj2k)

`cargo xtask c-test` builds `crates/pnj2k-capi/ctest/pnj2k_test.c`, a
program that calls every function and checks every struct's layout,
against the static library, as C and again as C++, and runs both.
`cargo +nightly xtask c-test --asan` does the same with the library and
the program built with AddressSanitizer.

### Building for speed

The release profile builds with one codegen unit and thin LTO. Cargo runs
no LTO on a crate built as a Rust library, a static library and a shared
library at once, which is what `cargo build` makes of this one. Building
one kind alone runs it, and gives a static library about a third the size:

    cargo rustc --package pnj2k-capi --release --lib --crate-type staticlib

The decoder is as fast either way. A library built for the CPU it will
run on, with `RUSTFLAGS="-C target-cpu=native"` or that CPU's name,
decoded 8 to 20% faster on a Zen 5; it runs on no CPU that lacks an
instruction of that one. [performance.md](performance.md) has the
measurements.

The `mimalloc` feature gives the library's own memory, which is a
decoder's and an encoder's buffers, parsed codestreams and messages, to
[mimalloc] in place of the system's allocator:

    cargo build --package pnj2k-capi --release --features mimalloc

What the library hands to the caller still comes from the caller's
`pnj2k_allocator`. A program that keeps a decoder for each thread, as
`pnj2k_decoder_new` asks, gains nothing: once its buffers have grown to
the images it decodes, a decoder allocates only the tables of each parse.
Decoding one image again, they have grown after one decode, or after up
to five for an image of more than five tiles, whose layouts take turns in
the five a decoder keeps. A program that makes a decoder for each image, or
decodes on many threads at once, gains a few per cent, and up to a sixth
with sixteen decodes at once. With the feature:

- A static link needs mimalloc's system libraries beside the standard
  library's: on Windows `advapi32`, `bcrypt`, `psapi`, `shell32` and
  `user32`. rustc lists them all for the library as it builds it:

      cargo rustc --package pnj2k-capi --release --lib --features mimalloc -- --print=native-static-libs

- The static library holds mimalloc's own functions (`mi_malloc` and the
  rest). A program that links mimalloc itself would define them twice: it
  links the shared library, or leaves the feature off.
- A Rust program that links this crate as a library takes mimalloc for
  its global allocator with it.

`cargo xtask c-test --mimalloc` runs the test program on a library built
with the feature.

## The ABI

Before anything else, a program checks that the library implements the ABI
its header describes:

```c
if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
    /* built against another pnj2k: do not call it */
}
```

`PNJ2K_ABI_VERSION` names the layout of every struct and the meaning of
every function, constant and status. It increases with every change that
would break a program built against an earlier header. Adding a function,
a constant, an enumeration value or a status does not, and neither does a
field added at the end of a struct or in its `reserved` bytes, which
`struct_size` tells apart (below).

`pnj2k_version()` returns the library's own version, such as `0.3.0`, and
`pnj2k_version_string()` its name with it, such as `ParanoidJ2K 0.3.0`,
for a program's log or about box. Neither is the ABI: compare
`pnj2k_abi_version()`.

ABI 3 changed what a zeroed `pnj2k_encode_params` means, from Second
Life's upload profile to Part 1's defaults: a program built for ABI 2 sets
`preset` to `PNJ2K_PRESET_SECOND_LIFE` to keep the profile.

ABI 4 changed what a decode does with no flag set, and the meaning of the
flag of value 2. A decode now runs the irreversible wavelet of components
of up to 8 bits in 16-bit fixed point by default, and the flag, once
`PNJ2K_FIXED_POINT`, is `PNJ2K_FLOATING_POINT`: a program built for ABI 3
that set it now sets nothing, and one that did not sets
`PNJ2K_FLOATING_POINT` to keep floating point.

ABI 5 changed what a decode that discards levels reports of its reach. It
reads no packet after the last of the resolutions it keeps, so
`pnj2k_reach.first`, once a reserved byte, gives the first entry of
`layers` that means anything, the levels discarded, those before it being
0; and `complete` is false where a packet went unread. A program built for
ABI 4 that read a reduced decode's reach for fewer discards asks
`pnj2k_codestream_reach` instead.

ABI 6 changed what a `quality_cap` of 0 means under
`PNJ2K_PRESET_SECOND_LIFE`: no cap, every layer filled to its size, where
it was the profile's own cap of 0.5. A program built for ABI 5 that wants
that cap sets `quality_cap` to 0.5; one that set
`PNJ2K_ENCODE_NO_QUALITY_CAP` gets what it got. With it the profile's
weighting changed as well: it is applied at half strength, whichever
`weighting` is set, and alpha's error counts one and a half times
colour's, so the profile's codestreams are not those of ABI 5.

Within ABI 6, `pnj2k_encode_params` gained `threads`, in the four bytes
that were `reserved` and had to be zero, and `pool`, at its end. A program
built against the header before them passes zero and a struct of 72
bytes, and encodes on its caller's thread as it did; one that named the
field writes `threads` where it wrote `reserved`.

The layouts are those of 64-bit targets, and the library builds for no
other, nor for a big-endian target, which the codec refuses. Each struct's
size is a multiple of 8 with no padding: what would be padding is a field
named `reserved`. Every size and field offset is fixed, and the library's
tests and the C test program check them.

## Conventions

- **Every struct opens with `struct_size`**, which the caller sets to its
  `sizeof` before passing it, for structs the library reads and those it
  fills alike. Zeroing a struct and setting `struct_size` is how to start
  one: zero is every field's default.

  ```c
  pnj2k_decode_params params;
  memset(&params, 0, sizeof params);
  params.struct_size = sizeof params;
  ```

  The library reads and writes only fields present within `struct_size`.
  Missing fields in older structs take their defaults. In newer input
  structs, unknown fields at the end or in `reserved` must be zero.
  Nonzero unknown fields give `PNJ2K_INVALID_ARGUMENT`. The library zeroes
  unknown fields in output structs. `pnj2k_image_free` and
  `pnj2k_buffer_free` neither read nor write unknown fields at the end, so
  that they free what the library allocated whatever those fields hold.

  `struct_size` must be at least the struct's size in the first ABI that
  defined it, no greater than 4096, and a multiple of 8. Invalid sizes give
  `PNJ2K_INVALID_ARGUMENT`. The alignment requirement prevents a struct
  from ending partway through a field.
- **`reserved` fields are zero.** A call refuses a struct it reads whose
  `reserved` field is not, and writes zero in every struct it fills.
- Enumeration fields and statuses use `uint32_t`. Assign named constants,
  such as `params.format = PNJ2K_FORMAT_RGBA8;`. Using an integer type
  allows future numeric values without creating an invalid enum value.
- **Functions that can fail return a `pnj2k_status`**, a `uint32_t`;
  `PNJ2K_OK` is 0, and the statuses are `#define`d constants. A call that
  takes a decoder keeps a message describing its failure, which
  `pnj2k_decoder_last_error` returns until the next parse, extend, reach,
  image info or decode on that decoder, or its free; a call that takes an
  encoder keeps one that `pnj2k_encoder_last_error` returns until the next
  encode or resize on it, or its free; and a transcode one that
  `pnj2k_transcoder_last_error` returns until the next transcode on its
  transcoder, or its free. Calls that take none of them keep no message:
  `pnj2k_status_message` gives a static description of any status.
- **Every pointer is checked for NULL**, and every `struct_size`, `reserved`
  field, enumeration value and flag. Every size and stride is checked
  against what it describes, with checked arithmetic: a stride shorter than
  a row, or a buffer smaller than its rows, is refused, and so is a stride
  whose rows would run past any buffer (`PNJ2K_INVALID_ARGUMENT`), so that
  nothing is read or written outside a buffer whatever the numbers. A
  pointer that may be NULL for none, or for a default, is refused NULL
  where its count or size is not 0, and `roi`, which has no count, where
  its `fields` bit names it. An array a `fields` bit names with a count
  of 0 is an empty list, NULL or not: no precincts given (the maximal
  ones), no progression changes, per-component parameters, comments or
  registration offsets, and for `layers` a request of no layers, which
  `PNJ2K_INVALID_REQUEST` refuses.
  Functions that free ignore NULL. A pointer that is not NULL must be
  valid: the library cannot tell.
- No panic crosses the C API boundary. An internal panic is a bug and
  returns `PNJ2K_INTERNAL`. It resets the affected decoder, encoder or
  transcoder, which can then be reused. A caller-supplied allocator may
  return NULL, producing `PNJ2K_OUT_OF_MEMORY`. Working memory uses the
  system allocator.
  Failure there normally aborts, as Rust does. Decode sample and working
  plane allocations use fallible reservations instead, returning
  `PNJ2K_OUT_OF_MEMORY` if refused.
- **Caller pointers are borrowed, never kept.** Each call is handed the bytes
  it reads; nothing retains a caller pointer after it returns. One-shot
  `pnj2k_decode` and `pnj2k_decode_planes` copy and keep a small raw
  codestream parse on the decoder (its comments and, from the second decode
  on, up to 4 KiB of the input's first bytes for main-header comparison) so
  later one-shot calls with the same mode and limits can reuse it until
  replaced or `pnj2k_decoder_free`.

## Threads

| Object | Rule |
|---|---|
| `pnj2k_decoder` | One thread at a time. A program makes one for each thread that decodes; it keeps its working memory between decodes. |
| `pnj2k_encoder` | One thread at a time, as a decoder; it keeps its working memory between encodes, a block coder for each thread an encode of its has spread over among it. |
| `pnj2k_transcoder` | One thread at a time, as an encoder; it keeps its working memory between transcodes of the same parameters, a code-block decoder and an HT block coder for each thread a transcode of its has spread over among it. |
| `pnj2k_codestream` | Any number of threads may decode from, transcode, ask the reach of, or query (`_info`, `_component`, `_comment`, `_image_info`) one codestream at once. `pnj2k_codestream_extend`, `pnj2k_codestream_parse_again` and `pnj2k_codestream_free` need it alone. |
| `pnj2k_cancel` | Any thread may raise or reset a token while decodes that were given it run. |
| `pnj2k_pool` | Any number of decoders, encoders and transcoders, each on its own thread, decode, encode and transcode on one pool at once. Freed once no decode, encode or transcode given it runs. |
| `pnj2k_planes` | An opaque handle: read from any number of threads, freed once, on any thread, which then runs `deallocate`. |
| `pnj2k_image`, `pnj2k_buffer` | Plain memory: the program's to share. Freed on any thread, which then runs `deallocate`. |

Objects may be freed on any thread. Returned objects can outlive the
decoder, encoder or transcoder that created them, provided their
allocator remains valid as described below.

### Sharing threads between decoders

A decode spread over threads (`pnj2k_decode_params.threads`) runs them on
its decoder's own, so a program with eight decoders that each ask for
sixteen threads can run 128 at once. A program that decodes on several
threads makes one pool and names it in every decode instead:

```c
pnj2k_pool *pool = pnj2k_pool_new(0);   /* as many threads as the machine runs */

/* on each decoding thread, with its own decoder: */
params.pool = pool;
params.threads = 0;                     /* up to all of the pool's */
status = pnj2k_decode(dec, data, len, &params, &image);

pnj2k_pool_free(pool);                  /* once no decode is using it */
```

The decodes then run no more threads between them than the pool has, and
one decode takes up the threads the others leave idle. `threads` is the
most of the pool's threads the decode spreads over: 0 for all of them, 1
for the caller's thread alone. Output, warnings and errors are those of a
decode on one thread, as ever.

With the crate's `parallel` feature the pool keeps its threads. The
calling thread decodes too: it runs the job that writes the output, which
can finish the decode alone, and hands the decode's other jobs to the
pool, whose threads take them up as they come free. So a decode starts at
once however busy the pool is, and is never stuck behind other decodes'
jobs. A decode whose code-blocks code too few bytes to repay other threads,
as most small textures and early prefixes do, runs on the calling thread
alone and hands the pool nothing. Without the feature a pool is a count of threads its
decodes may start between them: each decode starts what is spare when it
begins, up to what it asks for, and runs on its caller's thread alone when
none is. The library starts no thread a program did not ask for either
way: a decode with no pool and no `threads` runs on its caller's thread.

A pool that keeps its threads is best made of as many as the machine
runs at once, which 0 asks for. A decode's threads with no
code-block to decode wait for its transform rather than take up another
decode's work, so a program with about as many decoders at work as the
pool has threads decodes more by giving each a `threads` of 2 to 4 than
by letting each ask for the whole pool.

An encode spreads over threads as a decode does, and takes the same pools:
`pnj2k_encode_params.threads` asks for threads of the encoder's own, and
`pnj2k_encode_params.pool` names a pool to share, with decodes as well as
other encodes. The bytes are those of an encode on the caller's thread,
whatever the threads. An encode's threads read the image in, transform it
and code its code-blocks; its layers are laid out and its codestream
written on the caller's thread, and an image with little to code, a colour
one of about a hundred pixels a side, is encoded on the caller's thread
alone. Its threads wait for nothing, so encodes that share a pool give
each other nothing to wait for either.

What an encode's threads past the first reserve counts against what the
image allows its tile layouts, 16 bytes a sample and 64 MiB: the
magnitudes of its largest code-block for each thread that codes, and the
wavelet's working memory, a component's samples again, for each that
transforms. Sixteen threads add 8 MiB to the 0.1 MiB a megapixel texture
lays out, of 112 MiB. An encode whose layouts come near the allowance,
which takes code-blocks or precincts of a few samples, is
`PNJ2K_INVALID_REQUEST` on many threads where it is taken on few; on one
thread an encode counts what it counted before `threads` was a field.

A transcode spreads over threads as an encode does, with
`pnj2k_transcode_params.threads` and `pnj2k_transcode_params.pool`, to the
bytes of a transcode on the caller's thread. Its threads decode each
tile's code-blocks and code them again; the packet headers are read, and
the packets and marker segments written, on the caller's thread, and a
tile of fewer than about 32,000 samples is transcoded on the caller's
alone. What each thread past the first reserves, a code-block decoder's
buffers and the magnitudes of the largest code-block, counts against the
codestream's `max_decoded_bytes`, as a decode's code-block decoders do: a
transcode is `PNJ2K_LIMIT_EXCEEDED` on many threads only where that limit
is below a few hundred kilobytes a thread.

## Decoding into a buffer

`pnj2k_decode` parses and decodes in one call. The image's size comes from
`pnj2k_probe`, which reads only the main header, or from
`pnj2k_codestream_image_info` (below):

```c
/* Decodes a four-component codestream as RGBA into memory of the
 * program's: 0 on success, the caller then freeing *pixels. */
static int decode_rgba(pnj2k_decoder *dec, const uint8_t *data, size_t len,
                       uint8_t **pixels, uint32_t *width, uint32_t *height) {
    pnj2k_info info;
    memset(&info, 0, sizeof info);
    info.struct_size = sizeof info;
    if (pnj2k_probe(data, len, &info) != PNJ2K_OK || info.components != 4) {
        return -1;                        /* not decodable as RGBA */
    }

    pnj2k_decode_params params;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.format = PNJ2K_FORMAT_RGBA8;   /* four 8-bit components */

    pnj2k_image image;
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    image.size = (size_t)info.width * info.height * 4;
    image.pixels = (uint8_t *)malloc(image.size);
    if (!image.pixels) {
        return -1;
    }
    if (pnj2k_decode(dec, data, len, &params, &image) != PNJ2K_OK) {
        fprintf(stderr, "pnj2k: %s\n", pnj2k_decoder_last_error(dec));
        free(image.pixels);
        return -1;
    }
    *pixels = image.pixels;               /* rows image.stride bytes apart */
    *width = image.width;
    *height = image.height;
    return 0;
}
```

The decode sets `width`, `height`, `format` and `stride`. Set the input
`stride` to 0 for packed rows, or to at least the row's byte length. The
`stride` a call writes is the one the next call given the struct asks
for: zero it, or set your own, before handing the image to a decode or
image info whose rows may be longer, such as one that discards fewer
levels, or that call gives `PNJ2K_BUFFER_TOO_SMALL` for a buffer that is
large enough.
An undersized buffer or a stride shorter than a row gives
`PNJ2K_BUFFER_TOO_SMALL`. A nonzero stride whose rows exceed the valid address
range gives `PNJ2K_INVALID_ARGUMENT`. The decoder writes nothing beyond `size`.
On failure, the struct is unchanged, but pixel data may be partly written.

With `pixels` NULL the decoder allocates the pixels instead, from its
allocator, and sets `pixels`, `size` (the bytes the image takes),
`capacity` (the allocation's size, the library's alone) and `release`,
which `pnj2k_image_free` calls to free `capacity` bytes. The pixels count
toward `max_decoded_bytes` as rows the input `stride` apart: where they
are more, the decode gives `PNJ2K_LIMIT_EXCEEDED` before it asks the
allocator for them. Bytes between rows, which a stride longer than a row
leaves, are zero. The image does not
need its decoder to be freed. An image holding pixels the decoder allocated
is freed before anything fills it again: until then a decode or a resize
into it gives `PNJ2K_INVALID_ARGUMENT`, rather than lose the allocation.
`pnj2k_codestream_image_info` may describe such an image: it leaves
`pixels`, `capacity` and `release` alone, so the free still frees what was
allocated.

### What to decode

`pnj2k_decode_params`, all zero for the defaults:

| Field | Meaning | 0 means |
|---|---|---|
| `parse` | the mode and limits for `pnj2k_decode`'s parse | lenient, default limits |
| `cancel` | a cancellation token | none |
| `reduce` | resolution levels to discard: each side halved that many times, rounding up | full resolution |
| `first_component`, `component_count` | the components to decode, in order | every one |
| `format` | a `pnj2k_pixel_format` | the format the components suggest |
| `flags` | `PNJ2K_FLIP_ROWS` (last row first), `PNJ2K_FLOATING_POINT` (the 9/7 of components of up to 8 bits in 32-bit floating point, not the default 16-bit fixed point; a component whose packets read hold fine data, an image's alpha, a component with no level synthesised and an image of 32 by 32 pixels or fewer run in floating point either way, as [Planes](#planes) lists), `PNJ2K_FLOAT_PLANES`, `PNJ2K_SRGB` (a JP2 file's colours to sRGB), `PNJ2K_UPSAMPLE` (subsampled components to the image's size), `PNJ2K_INTERPOLATE` (interpolate between a subsampled component's samples where one of those two upsamples it, rather than repeat them) | none |
| `layers` | the most quality layers | all of them |
| `region_x`, `region_y`, `region_width`, `region_height` | a rectangle of the image as decoded, in the first component's samples (the image's pixels where the decode upsamples), clipped to the image; tiles it misses are not read | the whole image (width and height both 0) |
| `threads` | the threads to spread the decode over, the caller's among them, giving what a decode on the caller's alone gives, and at most as many as the machine runs at once; the decoder starts them for each decode, or with the crate's `parallel` feature keeps a pool | the caller's thread alone (0 or 1) |
| `pool` | a `pnj2k_pool` whose threads the decode spreads over, shared with every other decode given it; `threads` is then the most of them it takes, 0 for all (see [Sharing threads between decoders](#sharing-threads-between-decoders)) | the decoder's own threads (NULL) |

The formats are grey, grey and alpha, RGB and RGBA, each in 8 or 16 bits per
channel. A format takes as many components as it has channels; with none
named, one to four components give those, 16 bits deep where any component
is deeper than 8. Samples are scaled to the format's depth and clamped; one
that is not a whole number, of a lossy component deeper than the format or
one an interpolating upsampling blends, is rounded once, to the format's
depth, not to its component's first.
16-bit samples are in native byte order, the buffer aligned to 2 and the
stride even. Components a colour transform joins to those asked for are
decoded as well, but not output. A JP2 file decoded with no components named
gives its channels: palette indices looked up, channels in the order its
channel definitions give, a channel defined as several colours given once
for each.

`PNJ2K_SRGB` converts sYCC and restricted ICC colour to sRGB, and grey to
sRGB greyscale, using the first colour specification. Supported ICC profiles
are monochrome and three-component matrix-based input or display profiles.
Opacity is unchanged. Samples are rounded once to the output format's depth.
sRGB, greyscale and raw codestreams need no colour conversion.

This option implies `PNJ2K_UPSAMPLE`, which brings subsampled components
to the image size. Each pixel uses the sample at or before it on the
reference grid. `PNJ2K_UPSAMPLE` alone does no colour conversion.

`PNJ2K_INTERPOLATE` has either interpolate instead. A component's samples
lie on the reference grid at their index times the subsampling, moved by
its registration offset (CRG) against the first component's, whose own
samples are the pixels. A pixel on a sample takes it; one between samples
is interpolated linearly from the two about it along each axis, integers
exactly and rounded once to the nearest, a half upwards; past a
component's first or last sample, that sample stands. A component a JP2
file's palette looks up holds indices, which blended would name a third
entry, and is repeated, unless the request names components, which turns
the palette off. It takes no longer than repeating. The reference image
ITU-T T.803 Annex G compares a subsampled file with repeats samples, so a
decode held to its limits leaves the flag out. Alone, it does nothing.

Unsupported colour spaces give `PNJ2K_UNSUPPORTED`. Unreadable profiles
give `PNJ2K_INVALID_DATA`. `PNJ2K_SRGB` with an explicit component selection,
or with `pnj2k_decode_planes`, gives `PNJ2K_INVALID_REQUEST`.
ITU-T T.803 Annex G defines the JP2 reader conversion tests.

The decode flags are bits 0 to 5; any other bit, an encode flag's included,
gives `PNJ2K_INVALID_ARGUMENT`.

### How to parse

`pnj2k_parse_params`, all zero for the defaults:

| Field | Meaning | 0 means |
|---|---|---|
| `mode` | `PNJ2K_MODE_LENIENT`, or `PNJ2K_MODE_STRICT` to fail with `PNJ2K_STRICT` where lenient mode would warn | lenient |
| `max_width`, `max_height` | the widest and tallest image, in samples on the reference grid | 65535 each |
| `max_area` | the most samples on the reference grid, width times height | 65535 × 65535 |
| `max_components` | the most components | 16384 |
| `max_tiles` | the most tiles | 65535 |
| `max_code_blocks` | the most code-blocks, and the most precincts, in one tile | 2^24 |
| `max_decoded_bytes` | the most memory a decode may take for samples: the output, the working planes, the inverse transform's strips and lines, the code-block decoder's buffers, and what the decoder keeps for each component | 1 GiB |
| `max_layout_bytes` | the most memory the layout of code-blocks, precincts and their tag trees, with the contributions its packets add, may take: one tile's for a decode or a reach, every tile's together for an extended codestream | 256 MiB |
| `max_progression_volumes` | the most progression volumes a tile's walk through its packets takes from its POC marker segments | 2387055, the most a conforming codestream gives a tile: a full POC segment of 9361 in each of 255 tile-part headers |

The limits refuse images too large for the caller with
`PNJ2K_LIMIT_EXCEEDED` before anything is allocated for them. The volume
limit refuses nothing: a tile whose POC segments give more volumes is
walked through that many, and the decode warns
`PNJ2K_WARNING_TOO_MANY_VOLUMES`, which strict mode fails on.

`pnj2k_probe` checks an image against the default limits. A program that
raises them probes with `pnj2k_probe_with_limits`, handing it the same
`pnj2k_parse_params`, so that the probe takes what the parse takes; its
mode is checked and changes nothing.

## Codestreams: parse once, decode many

`pnj2k_codestream_parse` reads the main header and where each tile-part's
packets lie, and keeps no reference to the data. Each call on the
codestream is handed the data again, the same bytes or a longer prefix of
them, so a buffer that grows as bytes arrive can move between calls:

```c
pnj2k_codestream *cs = NULL;
if (pnj2k_codestream_parse(dec, data, len, NULL, &cs) != PNJ2K_OK) { ... }

pnj2k_info info;              /* zeroed, struct_size set */
pnj2k_codestream_info(cs, &info);
params.reduce = info.max_reduce < 2 ? info.max_reduce : 2;

pnj2k_image image;            /* zeroed, struct_size set */
if (pnj2k_codestream_image_info(dec, cs, &params, &image) == PNJ2K_OK
    && (image.pixels = (uint8_t *)malloc(image.size)) != NULL) {
    pnj2k_codestream_decode(dec, cs, data, len, &params, &image);

    /* More bytes of the same file arrived. */
    pnj2k_codestream_extend(dec, cs, data, longer_len);
    pnj2k_codestream_decode(dec, cs, data, longer_len, &params, &image);
    free(image.pixels);
}
pnj2k_codestream_free(cs);
```

- `pnj2k_codestream_info` fills `max_reduce`, the most levels a decode can
  discard, which a probe cannot know.
- `pnj2k_codestream_image_info` fills an image's width, height, format,
  stride and the `size` a decode of the same parameters needs, without
  decoding. It takes the `stride` it is given as the one asked for, as a
  decode does: zero it before sizing for a longer row.
- `pnj2k_codestream_extend` accepts a longer prefix of the same file,
  parses its headers again, and resumes at each tile's first incomplete
  packet. Changes to parameters, tile-parts or packed-header placement
  make it reread the tile. Decodes given exactly that data use the retained
  packets. Changed or shorter input gives `PNJ2K_DATA_MISMATCH`, so parse
  a new file afresh when reusing an input buffer. On failure or panic,
  existing headers remain, and later decodes read packets again.
- `pnj2k_codestream_parse_again` parses new data in place of a codestream's
  previous parse, keeping its mode and limits and reusing its storage. Where
  the new data is a raw codestream (not JP2) beginning with the main header
  that `pnj2k_codestream_parse_again` parsed last, plus the four bytes after
  it, and that header fit in 4 KiB and was read without warnings or PPM
  marker segments, the main header is taken again and only what follows it
  is parsed. `pnj2k_codestream_parse`, `pnj2k_codestream_parse_main_header`
  and `pnj2k_codestream_extend` keep nothing for this, so the first call
  after any of them parses the whole header and an extend in between drops
  what was kept. A program decoding one texture after another can keep one
  codestream per decoding thread instead of allocating and freeing one for
  each file. Comments read before the call are no longer valid after it,
  and on failure the codestream is left as it was. One-shot `pnj2k_decode`
  and `pnj2k_decode_planes` keep a small raw codestream parse on the decoder
  and reuse it in the same way when mode and limits match.
- `pnj2k_codestream_component` and `pnj2k_codestream_comment` describe the
  components and the comment marker segments, numbered in the order they
  appear, the main header's before the tile-parts'. A comment's bytes last
  until the codestream is extended, parsed again or freed.
- The parse's mode and limits hold for its decodes (`params.parse` is
  ignored).
- `pnj2k_codestream_parse` gives `PNJ2K_TRUNCATED` until the data holds
  the SOT marker that ends the main header, since a longer prefix may hold
  more of its segments. `pnj2k_codestream_parse_main_header`, which takes
  the same arguments, reads the main header alone, the segments the data
  holds whole, as a codestream of no tile-part: its image info and decodes
  are those of the image, mid-grey, with `PNJ2K_WARNING_TRUNCATED`, so a
  viewer can show the texture's first bytes at its size. Its levels and
  comments are those of the segments read; extend it as any codestream
  once more bytes come. Strict mode refuses it as `PNJ2K_STRICT`.

## Reach

How much of the codestream some data holds: for each number of discarded
levels, the quality layers whose packets are wholly present. A program
fetching a file in pieces asks it to decide whether the bytes it has are
enough:

```c
pnj2k_reach reach;            /* zeroed, struct_size set */
pnj2k_codestream_reach(dec, cs, data, len, &reach);
if (2 < reach.levels && reach.layers[2] > 0) {
    /* a decode discarding 2 levels has at least a layer */
}
```

`pnj2k_decoder_reach` gives the reach of the decoder's last decode. A
decode that discards levels reads a tile's packets only as far as the
last of the resolutions it keeps: its reach counts from `first`, the
levels it discarded, and `complete` says whether it read every packet.
`pnj2k_codestream_reach` reads every packet.

## Planes

`pnj2k_decode_planes` and `pnj2k_codestream_decode_planes` return each
requested component's decoded samples at its own size, precision and
signedness, including components deeper than 16 bits. Samples of the
reversible wavelet are exact. The irreversible wavelet of components of up
to 8 bits runs in 16-bit fixed point unless `PNJ2K_FLOATING_POINT` asks
for floating point. Some run in floating point either way: a component
whose packets the decode reads hold data fine enough for fixed point's own
rounding to count, a quantisation error of under about two code values RMS,
which most finely quantised whole files are and a prefix or a decode of
fewer layers is where what it reads is that fine
([behaviour.md](behaviour.md), "Fixed or floating point"); an image's
alpha, the second component of two or the fourth of four; a component the
decode synthesises no level of, its lowest resolution alone, where
`reduce` discards all its levels; every component of an image of 32 by 32
pixels or fewer at the resolution decoded (a region of a larger image keeps
fixed point); and planes of `PNJ2K_FLOAT_PLANES`.
With `PNJ2K_UPSAMPLE`, every plane has the image size; with
`PNJ2K_INTERPOLATE` as well, a sample between a component's own is a
blend of them, not one the codestream holds.
`*out` is NULL after every failure.

```c
pnj2k_planes *planes = NULL;
pnj2k_codestream_decode_planes(dec, cs, data, len, NULL, &planes);
for (size_t i = 0; i < pnj2k_planes_count(planes); i++) {
    pnj2k_plane p;            /* zeroed, struct_size set */
    pnj2k_planes_get(planes, i, &p);
    /* p.samples: p.height rows of p.width samples, p.stride bytes apart,
       of p.sample_type */
}
pnj2k_planes_free(planes);
```

Samples are `int32_t`, or `int64_t` for components deeper than 31 bits; with
`PNJ2K_FLOAT_PLANES`, `float`, unrounded and unclamped, or `double` past 16
bits. They stay valid until the planes are freed, which does not need the
decoder.

## Allocators

`pnj2k_decoder_new`, `pnj2k_encoder_new` and `pnj2k_transcoder_new` take
NULL or an allocator, which provides the memory a decoder, encoder or
transcoder hands to the program: the pixels of images a decoder allocates,
the samples of planes, which it copies there, and an encoder's or a
transcoder's codestream bytes. Their working memory comes from the system
allocator.

A plane is copied while the decode still holds it, and let go once it is
copied, so the planes and the largest of them again are held at once.
That counts toward `max_decoded_bytes`: where it is more, the decode
gives `PNJ2K_LIMIT_EXCEEDED` before it asks the allocator for a plane. A
decode into planes from the system allocator hands out the planes it
decoded, with no copy, but for a plane whose samples do not lie on
`PNJ2K_ALIGNMENT`: that one is copied to memory that does, and counted
the same way. It is a plane of one or two samples: the allocators of
64-bit Windows, glibc and macOS place every block on that alignment, and
mimalloc every block of more than 8 bytes.

Whichever allocator gave it, the memory handed to the program is aligned
to `PNJ2K_ALIGNMENT`, 16 bytes: an image's pixels, a plane's samples and
an encoder's or a transcoder's codestream bytes.

```c
static void *my_alloc(void *user, size_t size, size_t align) { ... }
static void my_free(void *user, void *ptr, size_t size, size_t align) { ... }

pnj2k_allocator alloc;
memset(&alloc, 0, sizeof alloc);
alloc.struct_size = sizeof alloc;
alloc.allocate = my_alloc;
alloc.deallocate = my_free;
alloc.user = my_pool;
pnj2k_decoder *dec = pnj2k_decoder_new(&alloc);
```

`allocate` returns NULL or `size` bytes aligned to `align`
(`PNJ2K_ALIGNMENT`, 16); `size` is never 0, and a NULL ends the call with
`PNJ2K_OUT_OF_MEMORY`. Memory off the alignment is given back to
`deallocate` and ends the call with `PNJ2K_INVALID_ARGUMENT`. `deallocate`
is given back the size and alignment it was asked for. `allocate` runs on the calling thread; `deallocate` on
whichever thread frees. Neither may unwind, neither may call a pnj2k
function on the decoder, encoder, transcoder or planes whose call it runs
in, and both must work for as long as anything they allocated lives. The
decoder, encoder or transcoder keeps a copy of the struct. Images and
buffers whose memory came from the program's own allocator may be freed
by the program instead of `pnj2k_image_free` or `pnj2k_buffer_free`,
given the size in their `capacity`; planes need `pnj2k_planes_free`.

## Warnings

What lenient mode worked around, from the last successful parse, extend or
decode on a decoder:

```c
for (size_t i = 0; i < pnj2k_decoder_warning_count(dec); i++) {
    pnj2k_warning w;          /* zeroed, struct_size set */
    pnj2k_decoder_warning(dec, i, &w);
    fprintf(stderr, "%s\n", w.message);
}
```

`kind` is a `pnj2k_warning_kind`, with `offset`, `code` and `tile` set where
the kind has them. The kinds for JP2 boxes (`PNJ2K_WARNING_MISSING_BOX`,
`PNJ2K_WARNING_MISPLACED_BOX`, `PNJ2K_WARNING_INVALID_BOX`) give the box's
type in `code`, its four bytes as a big-endian number. A file cut short warns
`PNJ2K_WARNING_TRUNCATED` and decodes to what its whole packets give.
Each warning the library gives has a kind of its own. A library newer
than the header may give a kind past the last the header names, which a
program reads as `PNJ2K_WARNING_OTHER`: the message describes it.
Messages last until the next parse, extend, reach, image info or decode on
the decoder, or its free. A transcoder keeps what a lenient decode of
its last successful transcode's input warns of alike
([Transcoding](#transcoding)).

## Cancellation

```c
pnj2k_cancel *token = pnj2k_cancel_new();
params.cancel = token;
/* another thread: */ pnj2k_cancel_raise(token);
/* the decode returns PNJ2K_CANCELLED at its next check */
pnj2k_cancel_reset(token);
pnj2k_cancel_free(token);
```

A decode checks between code-blocks and between transform levels. A token
must outlive the decodes given it.

## Encoding

`pnj2k_encode` writes an image of interleaved channels (1 to 16) as a
codestream or a JP2 file. All zeros but `struct_size` in
`pnj2k_encode_params`, or NULL, are Part 1's defaults
(`PNJ2K_PRESET_PART1`): one tile, 5 decomposition levels of the 9/7
wavelet (the 5/3 with `PNJ2K_ENCODE_REVERSIBLE`), 64x64 code-blocks, the
colour transform where the first three components allow it, LRCP, one
quality layer of every pass, and a raw codestream. `pnj2k_codestream_params`
and `pnj2k_jp2_params` change what the preset does not fix. The bytes come
from the encoder's allocator and carry their release function, so freeing
them needs no encoder:

```c
pnj2k_encoder *enc = pnj2k_encoder_new(NULL);

pnj2k_source src;
memset(&src, 0, sizeof src);
src.struct_size = sizeof src;
src.pixels = rgb;
src.size = (size_t)width * height * 3;
src.width = width;
src.height = height;
src.channels = 3;

/* Two layers: 4000 bytes, then every pass; 32x32 code-blocks. */
pnj2k_layer layers[2];
memset(layers, 0, sizeof layers);
layers[0].struct_size = layers[1].struct_size = sizeof layers[0];
layers[0].kind = PNJ2K_LAYER_BYTES;
layers[0].value = 4000;
layers[1].kind = PNJ2K_LAYER_ALL;

pnj2k_codestream_params cs;
memset(&cs, 0, sizeof cs);
cs.struct_size = sizeof cs;
cs.fields = PNJ2K_CS_LAYERS | PNJ2K_CS_CODE_BLOCKS;
cs.layers = layers;
cs.layer_count = 2;
cs.block_width = cs.block_height = 32;

pnj2k_encode_params params;
memset(&params, 0, sizeof params);
params.struct_size = sizeof params;
params.flags = PNJ2K_ENCODE_REVERSIBLE;
params.codestream = &cs;

pnj2k_buffer out;
memset(&out, 0, sizeof out);
out.struct_size = sizeof out;
if (pnj2k_encode(enc, &src, &params, &out) == PNJ2K_OK) {
    /* out.data, out.len */
    pnj2k_buffer_free(&out);
} else {
    fprintf(stderr, "%s\n", pnj2k_encoder_last_error(enc));
}
pnj2k_encoder_free(enc);
```

Set `preset` to `PNJ2K_PRESET_SECOND_LIFE` for the upload profile used by
Second Life and OpenSim viewers. It uses one tile, LRCP, 64x64 code-blocks
and 5 decomposition levels at every image size. Quality-layer targets are
600 and 2000 bytes, then four times larger up to an eighth of the raw image.
The preset weights error by contrast sensitivity for texels seen close
up, at half strength (each weight's square root), and counts alpha's
error one and a half times colour's. A `weighting` set with it is applied
at that half strength too; neither the strength nor alpha's weight has a
field. It has no quality cap: each layer is filled to its size.

For an RGBA image with alpha 255 everywhere, the preset writes three
components. Layer targets still use the original four-channel image size.
Programs built for ABI 2 must select this preset explicitly to retain
the behaviour of their previously zeroed parameter structs:

```c
params.preset = PNJ2K_PRESET_SECOND_LIFE;
params.flags = PNJ2K_ENCODE_FLIP_ROWS;         /* rows bottom to top */
params.content = PNJ2K_CONTENT_COLOUR;
params.comment = "uploaded";
```

The fields of `pnj2k_encode_params` apply over either preset, zero taking
the preset's:

| Field | Does |
|---|---|
| `comment` | a comment marker segment's text, NUL-terminated UTF-8, written in ISO/IEC 8859-15 (Latin-9) as its registration says; NULL for none |
| `flags` | `PNJ2K_ENCODE_REVERSIBLE` (lossless: the 5/3 wavelet, the reversible colour transform, every pass), `PNJ2K_ENCODE_FLIP_ROWS`, `PNJ2K_ENCODE_PACKET_LENGTHS` (PLT, added to the codestream's markers), `PNJ2K_ENCODE_FILL_TRANSPARENT` (fill the colour under alpha 0 from its neighbours, palette indices copied whole from one), `PNJ2K_ENCODE_NO_QUALITY_CAP` (the default; it makes a `quality_cap` that is set ignored) |
| `content` | `PNJ2K_CONTENT_COLOUR`; `PNJ2K_CONTENT_DATA` for packed maps (no colour transform, equal weights); `PNJ2K_CONTENT_NORMAL` for normal maps (renormalised when resized; lossless with a colour transform selected by estimated encoded size) |
| `weighting` | `PNJ2K_WEIGHTING_DEFAULT` (the preset's), `_OFF`, `_CHROMA`, or `_DISTANCE` with `pixels_per_degree` above 0 |
| `resize_width`, `resize_height` | resize first: colour in linear light, normals renormalised; by nearest pixels where a palette looks up a component, its samples being indices |
| `rate` | Second Life's layer schedule, its last lossy layer this fraction of the raw image, above 0 and at most 1, and at least 600 bytes; 0 for the preset's layers |
| `quality_cap` | estimated mean squared error per sample at which to stop adding passes, in 8-bit code values, above 0; 0 for no cap, the default of either preset; the cap is colour's, and an image's alpha (the second component of two or the fourth of four) takes passes up to each layer's size |
| `preset` | `PNJ2K_PRESET_PART1` or `PNJ2K_PRESET_SECOND_LIFE` |
| `threads` | the threads to spread the encode over, the caller's among them, giving the bytes an encode on the caller's alone gives, and at most as many as the machine runs at once; the encoder starts them for each encode, or with the `parallel` feature keeps them in a pool; what those past the first reserve counts against what the image allows; 0 or 1 for the caller's alone |
| `codestream` | a `pnj2k_codestream_params`, or NULL for the preset's |
| `jp2` | a `pnj2k_jp2_params` to write a JP2 file, or NULL for a raw codestream |
| `pool` | a `pnj2k_pool` whose threads the encode spreads over, shared with every decode and encode given it; `threads` is then the most of them it takes, 0 for all (see [Sharing threads between decoders](#sharing-threads-between-decoders)); NULL for the encoder's own |

The encode flags are bits 16 to 20, apart from the decode flags: an encode
refuses `PNJ2K_FLIP_ROWS`, and a decode `PNJ2K_ENCODE_FLIP_ROWS`, with
`PNJ2K_INVALID_ARGUMENT`.

### Codestream parameters

Each member of `pnj2k_codestream_params` counts only where `fields` names
it, so that 0 is a value where it is one (no levels, an origin of 0):

| Field bit | Members | Sets |
|---|---|---|
| `PNJ2K_CS_TILES` | `tile_width`, `tile_height`, `tile_x0`, `tile_y0` | the tile grid; 0 by 0 for one tile |
| `PNJ2K_CS_TILE_PARTS` | `tile_parts` | a `pnj2k_tile_parts` |
| `PNJ2K_CS_TILE_ALLOCATION` | `tile_allocation` | global, or tile by tile |
| `PNJ2K_CS_LEVELS` | `levels` | decomposition levels, 0 to 32 |
| `PNJ2K_CS_COLOUR_TRANSFORM` | `colour_transform` | on or off |
| `PNJ2K_CS_CODE_BLOCKS` | `block_width`, `block_height` | powers of two from 4 to 1024, at most 4096 samples |
| `PNJ2K_CS_BLOCK_STYLE` | `block_style` | `PNJ2K_BLOCK_*` flags |
| `PNJ2K_CS_PRECINCTS` | `precincts`, `precinct_count` | exponent pairs from the lowest resolution |
| `PNJ2K_CS_PROGRESSION` | `progression` | a `pnj2k_progression` |
| `PNJ2K_CS_PROGRESSION_CHANGES` | `progression_changes`, `progression_change_count` | POC volumes |
| `PNJ2K_CS_LAYERS` | `layers`, `layer_count` | one `pnj2k_layer` a layer: bytes, slope, PSNR or every pass |
| `PNJ2K_CS_QUANTISATION_STYLE`, `PNJ2K_CS_STEP`, `PNJ2K_CS_GUARD_BITS` | `quantisation_style`, `step`, `guard_bits` | expounded or derived, the base step, the fewest guard bits, 0 to 7 |
| `PNJ2K_CS_MARKERS` | `markers` | `PNJ2K_MARKER_*` flags: SOP, EPH, TLM, PLT, PLM, PPM, PPT |
| `PNJ2K_CS_PROFILE` | `profile` | Profile 0 or 1, refusing what breaks it |
| `PNJ2K_CS_COMPONENTS` | `components`, `component_count` | `pnj2k_component_params`, each with its own `fields` |
| `PNJ2K_CS_ROI` | `roi` | a `pnj2k_roi`: rectangles, a mask, components |
| `PNJ2K_CS_COMMENTS` | `comments`, `comment_count` | `pnj2k_comment`s, binary or text |
| `PNJ2K_CS_REGISTRATION` | `registration`, `registration_count` | CRG offsets |
| `PNJ2K_CS_HT_SETS` | `ht_sets` | a `pnj2k_ht_sets`: how HT code-blocks are written over several quality layers |

`PNJ2K_BLOCK_HT` in `block_style` codes the code-blocks with the block
coder of High-Throughput JPEG 2000 (ITU-T T.814) in place of Part 1's. The
codestream is then an HTJ2K one, and a JP2 header around it makes a JPH
file. Of the other `PNJ2K_BLOCK_*` flags it takes only
`PNJ2K_BLOCK_VERTICALLY_CAUSAL`. Over several quality layers its
code-blocks are written as `ht_sets` says: `PNJ2K_HT_SETS_SINGLE`, the
default, sends each code-block's one HT set whole in one layer, which
every HTJ2K decoder reads; `PNJ2K_HT_SETS_MULTIPLE` lets a layer add
refinement passes or send another set, which brings each layer nearer the
best image for its size and which few decoders read.

An array of structs (`layers`, `components`, ...) is read with the first
struct's `struct_size` as its stride, which every struct must give. A
field bit, enumeration value or flag the library does not know, and a
value its type cannot hold, are `PNJ2K_INVALID_ARGUMENT`; a value the
encoder refuses (levels past 32, a layer count of 0, a profile's
restriction) is `PNJ2K_INVALID_REQUEST`, its message naming it.

### JP2 files

`pnj2k_jp2_params` describes the JP2 header. A zeroed struct selects sRGB
for three or more colour channels and greyscale for fewer, with no optional
metadata. An image of more channels than its colour space has colours
always gets a channel definition box, which T.800 I.5.3.6 requires: with
no `channels` given, the colours in order and the rest of unspecified
type. Set `enumerated` to 16, 17 or 18, or supply a restricted ICC
profile through `icc` and `icc_len`, to choose the colour specification.
`palette_columns`, `palette_values` and `mapping` define a palette and its
component mapping. `channels` defines channel roles and associations.
Resolution fields and `PNJ2K_JP2_COLOURSPACE_UNKNOWN` control the remaining
metadata. Layer byte targets cover the codestream. JP2 boxes add to it.

### Deeper samples and planar images

`pnj2k_source.bits` of 9 to 16 takes rows of `uint16_t`, one component of
that precision a channel; 0 or 8 takes bytes. `pnj2k_encode_components`
takes a planar image: a `pnj2k_components` giving the image's area on the
reference grid and an array of `pnj2k_component_source`, each component's
samples of `uint8_t`, `uint16_t`, `int32_t` or `int64_t`, at its own size,
precision (1 to 38 bits), signedness and subsampling. Resizing and filling
under alpha take 8-bit interleaved images only, and an opaque alpha
channel of other images is kept.

### Checks

The encoder checks `out` first. If both `out.data` and `out.release` are
set, the buffer still holds library-owned bytes and encoding returns
`PNJ2K_INVALID_ARGUMENT`. Call `pnj2k_buffer_free` before reusing that
buffer. On failure, `out` is unchanged.

A source is checked as an output buffer is: its `stride`, 0 for packed
rows, must hold a row, and `size` its rows, or the encode gives
`PNJ2K_INVALID_REQUEST`; a stride whose rows would run past any buffer
gives `PNJ2K_INVALID_ARGUMENT`.

`pnj2k_resize` resizes as an encode would, into a buffer of the caller's,
for programs that keep the resized image: colour in linear light, normal
maps renormalised, data as it is. It takes 8-bit rows. It sets the image's
`width`, `height` and `stride`, and its `format` for one to four channels
(0 for more). The output's rows are `width` pixels of the source's
channels, `stride` bytes apart (0 for packed), and are checked before the
resize:

| Status | Why |
|---|---|
| `PNJ2K_BUFFER_TOO_SMALL` | the stride is shorter than a row, or `size` smaller than the rows |
| `PNJ2K_INVALID_ARGUMENT` | NULL pixels, pixels a decode allocated, a stride whose rows would run past any buffer, a buffer overlapping the source, an unknown `content` |
| `PNJ2K_INVALID_REQUEST` | a source the encoder cannot take, rows deeper than 8 bits, or a size of no samples or more than 32768 per side |

## Transcoding

`pnj2k_transcode` turns a Part 1 codestream into an HTJ2K one (ITU-T
T.814), and a JP2 file into a JPH file of the same header, without
decoding to pixels. Each code-block's passes are decoded to the quantised
magnitudes they give and coded again with the HT block coder; the
wavelet, quantisation, tiles, precincts and progression stay as they are,
so the output decodes to the samples the input decodes to, and decodes
several times as fast. The transcode takes a codestream that
`pnj2k_codestream_parse` made, with the data it was parsed from or a
longer prefix of it; a prefix gives the quality layers it holds whole.
An input that is HTJ2K already, an HTJ2K codestream or a JPH file,
passes through as it is. A transcoder, like an encoder, keeps its
working memory from one transcode to the next of the same parameters,
and is used by one thread at a time. The bytes come from its allocator
and carry their release function, so freeing them needs no transcoder:

```c
pnj2k_transcoder *tr = pnj2k_transcoder_new(NULL);

pnj2k_codestream *cs = NULL;
if (pnj2k_codestream_parse(dec, data, len, NULL, &cs) != PNJ2K_OK) { ... }

pnj2k_transcode_params params;
memset(&params, 0, sizeof params);
params.struct_size = sizeof params;
params.layers = PNJ2K_TRANSCODE_LAYERS_KEPT;   /* the input's layers */

pnj2k_buffer out;
memset(&out, 0, sizeof out);
out.struct_size = sizeof out;
pnj2k_transcode_report report;   /* zeroed, struct_size set; or NULL */
memset(&report, 0, sizeof report);
report.struct_size = sizeof report;
if (pnj2k_transcode(tr, cs, data, len, &params, &out, &report) == PNJ2K_OK) {
    /* out.data, out.len: report.layers layers */
    pnj2k_buffer_free(&out);
} else {
    fprintf(stderr, "%s\n", pnj2k_transcoder_last_error(tr));
}
pnj2k_codestream_free(cs);
pnj2k_transcoder_free(tr);
```

`pnj2k_transcode_params`, all zero, or NULL, for the defaults:

| Field | Meaning | 0 means |
|---|---|---|
| `layers` | a `pnj2k_transcode_layers`: `PNJ2K_TRANSCODE_LAYERS_ONE`, one layer, each code-block's passes in its precinct's first packet, the fewest packets; `PNJ2K_TRANSCODE_LAYERS_KEPT`, the input's layers and packets, each code-block's one HT set in the layer of its last cleanup pass, the transcoding of T.814 8.8; `PNJ2K_TRANSCODE_LAYERS_EXACT`, the input's layers and packets, each decoding to what the input's does, a code-block taking another HT set where a layer takes it past the one it has, which takes a codestream of many layers to several times its bytes and which some decoders do not read | one layer |
| `magnitude_bound` | the MAGB parameter B, 8 to 74, to hold the HT cleanup magnitudes to, as a decoder that claims that bound (T.814 8.7.3, T.803's MMAGB) reads them, dropping as few of each code-block's last passes as that takes | no bound but the codestream's |
| `threads` | the threads to spread the transcode over, the caller's among them, giving the bytes a transcode on the caller's alone gives; at most as many as the machine runs at once, started for each transcode or, with the `parallel` feature, kept in a pool | the caller's thread alone (0 or 1) |
| `pool` | a `pnj2k_pool` whose threads the transcode spreads over, shared with decodes, encodes and other transcodes; `threads` is then the most of them it takes, 0 for all (see [Sharing threads between decoders](#sharing-threads-between-decoders)) | the transcoder's own threads (NULL) |

`report`, which may be NULL, is filled when the transcode succeeds: the
quality layers the input held whole (`layers_held`) and those written
(`layers`), the code-blocks that held a coding pass, the passes the bound
dropped and the code-blocks that lost one, the HT sets written beyond one
a code-block, the code-blocks of which a layer of
`PNJ2K_TRANSCODE_LAYERS_EXACT` decodes otherwise than the input's, and
the bound B that the output's CAP marker segment gives, the least that
holds every cleanup pass written; and `repairs`, what the transcode
repaired or carried (below). Its `struct_size` is checked before the
transcode begins.

The transcode keeps the codestream's mode. One parsed in strict mode is
refused, `PNJ2K_STRICT`, whatever a strict decode of it refuses, the
message naming the warning. One parsed in lenient mode is transcoded
wherever a lenient decode of it succeeds, whatever that decode works
around, and the output decodes, at every resolution and every layer the
transcode keeps, to the samples the decode gives there. A flaw with a
pixel-free repair is repaired, and the output conforms: a strict decode
reads it with no warning. A flaw with none is carried into the output,
which a lenient decode then reads as one of the input does and a strict
decode refuses. `repairs` says which, each a flag of its own bit, the
Rust API's `Repairs`:

| Flag | Repaired or carried |
|---|---|
| `PNJ2K_TRANSCODE_HEADERS` | marker segments and tile-parts a lenient parse worked around damage to, written again from what it took; a main header's colour transform that some tiles apply and others skip, a COD of their own naming none in those that skip it |
| `PNJ2K_TRANSCODE_MISSING_TILES` | a tile the codestream holds no tile-part of, written as a tile-part of no packets, which decodes to the middle of each component's range as the missing tile does |
| `PNJ2K_TRANSCODE_PACKETS` | damaged packets written as a lenient read recovers them: those it leaves unread empty, bytes no packet takes left out, a missing EPH marker put in, packed headers ended whole in each marker segment |
| `PNJ2K_TRANSCODE_CODE_BLOCKS` | damaged code-blocks coded again from what a lenient decode recovers of them, and background bits from 2^Mb under a region of interest cut as the decode cuts them |
| `PNJ2K_TRANSCODE_COLOUR_TRANSFORM` | a colour transform a decode of a tile skips, written as none |
| `PNJ2K_TRANSCODE_COLOUR_TRANSFORM_DEPTH` | carried: a colour transform over components of other bit depths, which a lenient decode applies all the same |
| `PNJ2K_TRANSCODE_PROGRESSION_SAMPLING` | packets in RPCL or PCRL order over samples not a power of two apart, written in CPRL order |
| `PNJ2K_TRANSCODE_PROGRESSION_VOLUMES` | progression changes past the codestream's limits, cut to those a decode walks |
| `PNJ2K_TRANSCODE_BOXES` | a JP2 header box a lenient parse read past, or that the JP2 file writer refuses, written afresh as what a lenient decode uses of it |
| `PNJ2K_TRANSCODE_PASSED_THROUGH` | carried: an input that is HTJ2K already, the output being the input, after a decode of it in the codestream's mode |
| `PNJ2K_TRANSCODE_BOXES_LEFT_OUT` | carried: what a JP2 header says that a JPH file cannot, as a second opacity channel, left out; a decode into pixels may then give otherwise than one of the input |
| `PNJ2K_TRANSCODE_REGION_SHIFT` | a region-of-interest shift past 37, which HTJ2K does not allow, lowered to the least that sets the region apart, which is 37 at the most |
| `PNJ2K_TRANSCODE_BACKGROUND_BITS` | carried: background bits from 2^Mb under a region of interest, in a code-block where cut they leave a coefficient no HT set codes, kept for a lenient decode of the output to cut as one of the input does |

Bit 12 (`1 << 12`) is reserved.

`repairs & PNJ2K_TRANSCODE_CARRIED` is not zero where something was
carried, or an HTJ2K input passed through. Each flag keeps its bit from
release to release, and a library newer than the header may set one the
header does not name. The header says each flag in full.

The codestream's limits hold, and its `max_decoded_bytes` bounds what the
transcode writes as well. `PNJ2K_INVALID_REQUEST` refuses a prefix that
holds no layer whole, which a later prefix may, and a bound outside 8 to
74, but for one past 255, past the field's range, which is
`PNJ2K_INVALID_ARGUMENT`; `PNJ2K_UNSUPPORTED` what the Rust API lists, as
a code-block of more bit-planes than the decoder holds, and in a strict
transcode a region-of-interest shift past 37. A transcode cannot be
cancelled.

`out` is checked first, as an encode checks it ([Checks](#checks)): a
buffer still holding the library's bytes is `PNJ2K_INVALID_ARGUMENT`. A
failure leaves `out` and `report` as they were, and keeps a message that
`pnj2k_transcoder_last_error` returns. A transcode that succeeded keeps
what a lenient decode of the input warns of, of the layers the transcode
keeps, in the order the decode gives them, read as a decoder's warnings
are ([Warnings](#warnings)), with `pnj2k_transcoder_warning_count` and
`pnj2k_transcoder_warning`: a prefix warns `PNJ2K_WARNING_TRUNCATED`, a
colour transform of one component `PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED`
beside `PNJ2K_TRANSCODE_COLOUR_TRANSFORM`. A strict transcode keeps none.
A tile's warnings of its code-blocks come in the order the tile lays the
blocks out, which may take two kinds the other way round from a decode.
The message and the warnings last until the next transcode on the
transcoder, or its free.

## Statuses

| Status | Meaning |
|---|---|
| `PNJ2K_OK` | success |
| `PNJ2K_NOT_JPEG2000` | neither a codestream nor a JP2 file |
| `PNJ2K_TRUNCATED` | the data ends before the main header does |
| `PNJ2K_INVALID_DATA` | a header holds a value the standard does not allow |
| `PNJ2K_UNSUPPORTED` | outside Part 1, or outside what pnj2k decodes or transcodes |
| `PNJ2K_LIMIT_EXCEEDED` | the image is larger than the limits allow, or the pixels or planes the decoder would allocate for the caller are |
| `PNJ2K_INVALID_REQUEST` | components, levels or a format the codestream cannot give; an image the encoder or a resize cannot take: no samples, a side over 32768, other than 1 to 16 channels, a source buffer or stride too short, a comment with a character Latin-9 does not have or of over 65531 characters, a size to resize to out of range; encode parameters outside Part 1's limits or that do not fit the image, the message naming which; a transcode of a prefix that holds no layer whole, or to a magnitude bound outside 8 to 74 |
| `PNJ2K_DATA_MISMATCH` | not the data the codestream was parsed from, or a longer prefix of it |
| `PNJ2K_STRICT` | strict mode met something lenient mode works around |
| `PNJ2K_CANCELLED` | the token was raised |
| `PNJ2K_INVALID_ARGUMENT` | a NULL pointer, a wrong `struct_size`, a `reserved` field set, an unknown value or flag, a stride whose rows run past any buffer, a struct still holding memory the library allocated, a comment that is not UTF-8 |
| `PNJ2K_BUFFER_TOO_SMALL` | an output buffer or its stride is too small |
| `PNJ2K_OUT_OF_MEMORY` | an allocator returned NULL: the program's, or the system's for memory handed to the program, for a decode's samples, working planes and tile layouts, or for an encode's or a resize's working memory |
| `PNJ2K_INTERNAL` | a bug in pnj2k, caught; the decoder, encoder or transcoder is reset |

## Not in the C API

The C API reaches every option of a decode request, every limit, the
probe, parse, extend, reach, comments, components and planes, every
codestream option of the encoder, the JP2 writer's options, resizing,
every option of the transcoder and pools. These parts of the Rust API it
does not reach:

- A JP2 or JPH file's header as read (`Codestream::jp2_header`): its
  colour specifications and an ICC profile's bytes, palette, component
  mapping, channel definitions and resolutions. `pnj2k_info.jp2` says
  only that the data is a JP2 file, so a C program converts colour
  through `PNJ2K_SRGB` or not at all, cannot tell opacity from colour by
  the channel definitions, and reads no resolution.
- Of the main header's summary (`Info`), the code-block style flags, the
  precinct sizes and the SOP and EPH flags of its coding style
  (`code_block_style`, `precincts()`, `sop`, `eph`), and the profile
  numbers a PRF or CPF marker segment gives (`profile_number`,
  `corresponding_profile`). `pnj2k_info` has the rest.
- The component registration offsets read (`Codestream::registration`);
  an encode writes them (`PNJ2K_CS_REGISTRATION`).
- `Codestream::layer_ends`, where each quality layer ends.
- An interleaved source's origin on the reference grid
  (`ImageRef::offset`, `ImageRef16::offset`): `pnj2k_source` has none,
  though planar components have `x0` and `y0`.
- The encoder's `drop_opaque_alpha` (the preset's choice holds),
  `comment_bytes` (a comment registered as text whose bytes are not
  UTF-8: C's text comments are UTF-8), `weighting_strength` and
  `alpha_weight`; and a name
  for `Weighting::NEAR`, the preset's weighting, which a C program sets
  as `PNJ2K_WEIGHTING_DISTANCE` with `pixels_per_degree` 17.453293.

[cargo-c]: https://github.com/lu-zero/cargo-c
[mimalloc]: https://github.com/microsoft/mimalloc
