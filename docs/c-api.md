# The C API

This page is for C and C++ programmers using `pnj2k-capi`, pnj2k's C
library. It shows how the library's functions and structs fit together:
building and linking, the rules every call follows, then decoding,
encoding, transcoding and threads. The header,
`crates/pnj2k-capi/include/pnj2k.h`, documents each declaration on its
own.

The library can:

- **Decode:** probe, parse, and decode into your buffer or into
  component planes, with warnings, reach and cancellation.
- **Encode:** write codestreams and JP2 files, with Part 1's defaults or
  the Second Life upload preset.
- **Transcode:** turn Part 1 codestreams and JP2 files into HTJ2K
  codestreams and JPH files.

[Not in the C API](#not-in-the-c-api) lists what of the Rust API it
leaves out.

New to JPEG 2000? The README's
[JPEG 2000 in five minutes](../README.md#jpeg-2000-in-five-minutes)
explains the terms this page uses, and the crate guide's
[glossary](../crates/pnj2k/README.md#new-to-jpeg-2000) adds components,
code-blocks, passes, precincts and packets.

## Contents

- [Building and linking](#building-and-linking)
- [The ABI](#the-abi)
- [Conventions](#conventions)
- [Decoding into a buffer](#decoding-into-a-buffer)
- [Codestreams: parse once, decode many](#codestreams-parse-once-decode-many)
- [Streams: decode a file as it arrives](#streams-decode-a-file-as-it-arrives)
- [Reach](#reach)
- [Planes](#planes)
- [Warnings](#warnings)
- [Cancellation](#cancellation)
- [Allocators](#allocators)
- [Encoding](#encoding)
- [Transcoding](#transcoding)
- [Threads](#threads)
- [Statuses](#statuses)
- [Upgrading from an earlier ABI](#upgrading-from-an-earlier-abi)
- [Not in the C API](#not-in-the-c-api)

## Building and linking

```sh
cargo build --package pnj2k-capi --release
```

This writes the static library, `target/release/pnj2k_capi.lib` on
Windows or `libpnj2k_capi.a` elsewhere, and the shared library beside
it.

A static link also needs the system libraries Rust's standard library
uses. rustc lists them for the platform it targets:

```sh
rustc --crate-type=staticlib --print=native-static-libs --crate-name=empty - < /dev/null
```

On Windows, write `< NUL` in place of `< /dev/null`.

Or let [cargo-c] install the library as `pnj2k`, with its header and a
pkg-config file. The pkg-config file lists the system libraries too:

```sh
cargo cinstall --package pnj2k-capi --release --prefix /usr/local
cc app.c $(pkg-config --cflags --libs --static pnj2k)
```

### Testing the library

`cargo xtask c-test` builds `crates/pnj2k-capi/ctest/pnj2k_test.c`
against the static library, as C and again as C++, and runs both. The
program calls every function and checks every struct's layout.

- `cargo +nightly xtask c-test --asan` does the same, with the library
  and the program built with AddressSanitizer.
- `cargo xtask c-test --mimalloc` runs the test program on a library
  built with the [`mimalloc` feature](#the-mimalloc-feature).

### Building for speed

**Link-time optimisation.** The release profile builds with one codegen
unit and thin LTO. But Cargo runs no LTO on a crate built as a Rust
library, a static library and a shared library at once, and that is
what `cargo build` makes of this one. Building one kind alone runs LTO,
and gives a static library about a third the size:

```sh
cargo rustc --package pnj2k-capi --release --lib --crate-type staticlib
```

The decoder is as fast either way.

**Building for one CPU.** A library built for the CPU it will run on,
with `RUSTFLAGS="-C target-cpu=native"` or that CPU's name, decoded 8 to
20% faster on a Zen 5. It runs on no CPU that lacks an instruction of
that one. [performance.md](performance.md) has the measurements.

### The `mimalloc` feature

The `mimalloc` feature gives the library's own memory to [mimalloc] in
place of the system's allocator. That memory is a decoder's and an
encoder's buffers, parsed codestreams and messages. What the library
hands to the caller still comes from the caller's `pnj2k_allocator`
([Allocators](#allocators)).

```sh
cargo build --package pnj2k-capi --release --features mimalloc
```

Whether it helps depends on how a program uses decoders:

- **A decoder for each thread**, as `pnj2k_decoder_new` asks: it gains
  nothing. Once its buffers have grown to the images it decodes, a
  decoder allocates only the tables of each parse. Decoding one image
  again, the buffers have grown after one decode, or after up to five
  for an image of more than five tiles, whose layouts take turns in the
  five a decoder keeps.
- **A decoder for each image, or decodes on many threads at once:** it
  gains a few per cent, and up to a sixth with sixteen decodes at once.

What the feature asks of a link:

- A static link needs mimalloc's system libraries beside the standard
  library's: on Windows `advapi32`, `bcrypt`, `psapi`, `shell32` and
  `user32`. rustc lists them all for the library as it builds it:

  ```sh
  cargo rustc --package pnj2k-capi --release --lib --features mimalloc -- --print=native-static-libs
  ```

- The static library holds mimalloc's own functions (`mi_malloc` and
  the rest). A program that links mimalloc itself would define them
  twice: such a program links the shared library, or leaves the feature
  off.
- A Rust program that links this crate as a library takes mimalloc as
  its global allocator with it.

## The ABI

Before anything else, a program checks that the library implements the
ABI its header describes:

```c
if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
    /* built against another pnj2k: do not call it */
}
```

`PNJ2K_ABI_VERSION` names the layout of every struct, and the meaning
of every function, constant and status. It increases with every change
that would break a program built against an earlier header. These do
not increase it:

- adding a function, a constant, an enumeration value or a status;
- adding a field at the end of a struct, or in its `reserved` bytes,
  which `struct_size` tells apart ([Conventions](#conventions)).

`pnj2k_version()` returns the library's own version, such as `0.3.0`.
`pnj2k_version_string()` returns its name with it, such as
`ParanoidJ2K 0.3.0`, for a program's log or about box. Neither is the
ABI: compare `pnj2k_abi_version()`.

The layouts are those of 64-bit targets. The library builds for no
other, nor for a big-endian target, which the codec refuses. Each
struct's size is a multiple of 8, with no padding: what would be padding
is a field named `reserved`. Every size and field offset is fixed, and
the library's tests and the C test program check them.

A program built for an earlier ABI: see
[Upgrading from an earlier ABI](#upgrading-from-an-earlier-abi).

## Conventions

Every call follows these rules.

### Every struct starts with `struct_size`

The caller sets `struct_size` to the struct's `sizeof` before passing
it. This holds for the structs the library reads and for those it fills.
To start a struct, zero it and set `struct_size`: zero is every field's
default.

```c
pnj2k_decode_params params;
memset(&params, 0, sizeof params);
params.struct_size = sizeof params;
```

`PNJ2K_INIT` does both where the struct is declared:

```c
pnj2k_decode_params params = PNJ2K_INIT(pnj2k_decode_params);
```

`struct_size` lets programs and libraries of different ages work
together:

- The library reads and writes only the fields present within
  `struct_size`.
- In an older, shorter struct, the missing fields take their defaults.
- In a newer, longer input struct, unknown fields, at the end or in
  `reserved`, must be zero. Nonzero ones give `PNJ2K_INVALID_ARGUMENT`.
- In output structs, the library zeroes unknown fields.
- `pnj2k_image_free` and `pnj2k_buffer_free` neither read nor write
  unknown fields at the end. So they free what the library allocated,
  whatever those fields hold.

`struct_size` must be:

- at least the struct's size in the first ABI that defined it;
- no greater than 4096;
- a multiple of 8. This stops a struct from ending partway through a
  field.

Other sizes give `PNJ2K_INVALID_ARGUMENT`.

### `reserved` fields are zero

A call refuses a struct it reads whose `reserved` field is not zero. It
writes zero in every struct it fills.

### Enumerations are `uint32_t`

Enumeration fields and statuses use `uint32_t`. Assign the named
constants, such as `params.format = PNJ2K_FORMAT_RGBA8;`. An integer
type lets later versions add numeric values without creating an invalid
enum value.

### Functions that can fail return a status

A `pnj2k_status` is a `uint32_t`. `PNJ2K_OK` is 0, and the statuses are
`#define`d constants ([Statuses](#statuses)).

A call that takes a decoder, an encoder or a transcoder keeps a message
describing its failure:

| A call that takes | Keeps a message, returned by | Until |
|---|---|---|
| a decoder | `pnj2k_decoder_last_error` | the next parse, extend, stream update, reach, layer ends, image info or decode on that decoder, or its free |
| an encoder | `pnj2k_encoder_last_error` | the next encode or resize on it, or its free |
| a transcoder | `pnj2k_transcoder_last_error` | the next transcode on it, or its free |

Calls that take none of them keep no message. `pnj2k_status_message`
gives a static description of any status.

### Every argument is checked

The library checks every pointer for NULL, and every `struct_size`,
`reserved` field, enumeration value and flag.

It checks every size and stride against what it describes, with checked
arithmetic, so that nothing is read or written outside a buffer whatever
the numbers:

- a stride shorter than a row is refused;
- a buffer smaller than its rows is refused;
- a stride whose rows would run past any buffer is refused
  (`PNJ2K_INVALID_ARGUMENT`).

Pointers that may be NULL:

- A pointer that may be NULL, for none or for a default, is refused NULL
  where its count or size is not 0. `roi`, which has no count, is
  refused NULL where its `fields` bit names it.
- An array that a `fields` bit names, with a count of 0, is an empty
  list, NULL or not. That means no precincts given (the maximal ones),
  and no progression changes, per-component parameters, comments or
  registration offsets. For `layers` it means a request of no layers,
  which `PNJ2K_INVALID_REQUEST` refuses.
- Functions that free ignore NULL.
- A pointer that is not NULL must be valid: the library cannot tell.

### Panics and memory failures are statuses

- No panic crosses the C API boundary. An internal panic is a bug. It
  returns `PNJ2K_INTERNAL`, and resets the affected decoder, encoder or
  transcoder, which can then be reused.
- A caller-supplied allocator may return NULL, which gives
  `PNJ2K_OUT_OF_MEMORY`.
- Working memory comes from the system allocator. Failure there
  normally aborts, as Rust does. A decode's sample and working plane
  allocations use fallible reservations instead, and give
  `PNJ2K_OUT_OF_MEMORY` if refused.

### Caller pointers are borrowed, never kept

Each call is handed the bytes it reads. Nothing keeps a caller's pointer
after the call returns.

What the library does keep, it copies. The one-shot `pnj2k_decode` and
`pnj2k_decode_planes` copy and keep a small raw codestream parse on the
decoder: its comments and, from the second decode on, up to 4 KiB of the
input's first bytes for comparing main headers. Later one-shot calls
with the same mode and limits can reuse it, until it is replaced or
`pnj2k_decoder_free` runs.

## Decoding into a buffer

`pnj2k_decode` parses and decodes in one call. Get the image's size
first from `pnj2k_probe`, which reads only the main header, or from
`pnj2k_codestream_image_info` ([below](#codestreams-parse-once-decode-many)):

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

The decode sets the image's `width`, `height`, `format` and `stride`.

**The stride.** Set the input `stride` to 0 for packed rows, or to at
least the row's byte length. The `stride` a call writes is the one the
next call given the struct asks for. So before handing the image to a
decode or image info whose rows may be longer, such as one that discards
fewer levels, zero the stride or set your own. Otherwise that call gives
`PNJ2K_BUFFER_TOO_SMALL` for a buffer that is large enough.

**Errors.**

| Problem | Status |
|---|---|
| An undersized buffer, or a stride shorter than a row | `PNJ2K_BUFFER_TOO_SMALL` |
| A nonzero stride whose rows exceed the valid address range | `PNJ2K_INVALID_ARGUMENT` |

The decoder writes nothing beyond `size`. On failure the struct is
unchanged, but pixel data may be partly written.

### Letting the library allocate the pixels

With `pixels` NULL, the decoder allocates the pixels instead, from its
[allocator](#allocators). It sets:

- `pixels`;
- `size`, the bytes the image takes;
- `capacity`, the allocation's size, which is the library's alone;
- `release`, which `pnj2k_image_free` calls to free `capacity` bytes.

The rules:

- The pixels count toward `max_decoded_bytes` as rows the input `stride`
  apart. Where they are more, the decode gives `PNJ2K_LIMIT_EXCEEDED`
  before it asks the allocator for them.
- Bytes between rows, which a stride longer than a row leaves, are zero.
- The image does not need its decoder to be freed.
- Free an image holding pixels the decoder allocated before anything
  fills it again. Until then, a decode or a resize into it gives
  `PNJ2K_INVALID_ARGUMENT`, rather than lose the allocation.
- `pnj2k_codestream_image_info` may describe such an image. It leaves
  `pixels`, `capacity` and `release` alone, so the free still frees what
  was allocated.

### What to decode

`pnj2k_decode_params`. All zero gives the defaults.

| Field | Meaning | 0 means |
|---|---|---|
| `parse` | the mode and limits for `pnj2k_decode`'s parse ([How to parse](#how-to-parse)) | lenient, default limits |
| `cancel` | a [cancellation](#cancellation) token | none |
| `reduce` | resolution levels to discard: each side is halved that many times, rounding up | full resolution |
| `first_component`, `component_count` | the components to decode, in order | every one |
| `format` | a `pnj2k_pixel_format` ([Pixel formats](#pixel-formats)), for a decode into pixels | the format the components suggest |
| `flags` | the decode flags below | none |
| `layers` | the most quality layers | all of them |
| `region_x`, `region_y`, `region_width`, `region_height` | a rectangle of the image as decoded, in the first component's samples (the image's pixels where the decode upsamples), clipped to the image. Tiles it misses are not read. | the whole image (width and height both 0) |
| `threads` | the threads to spread the decode over, the caller's among them, at most as many as the machine runs at once. The result is what a decode on the caller's thread alone gives. The decoder starts them for each decode, or with the crate's `parallel` feature keeps a pool ([Threads](#threads)). | the caller's thread alone (0 or 1) |
| `pool` | a `pnj2k_pool` whose threads the decode spreads over, shared with every other decode given it. `threads` is then the most of them it takes, 0 for all ([Sharing threads between decoders](#sharing-threads-between-decoders)). | the decoder's own threads (NULL) |

The decode flags:

| Flag | Effect |
|---|---|
| `PNJ2K_FLIP_ROWS` | Last row first, in a decode into pixels. |
| `PNJ2K_FLOATING_POINT` | Runs the 9/7 wavelet of components of up to 8 bits in 32-bit floating point, not the default 16-bit fixed point. A component whose packets read hold fine data, an image's alpha, a component with no level synthesised, and an image of 32 by 32 pixels or fewer run in floating point either way, as [Planes](#planes) lists. |
| `PNJ2K_FLOAT_PLANES` | Planes of floating-point samples, in a decode into planes ([Planes](#planes)). |
| `PNJ2K_SRGB` | Converts a JP2 file's colours to sRGB ([Colour and upsampling](#colour-and-upsampling)). |
| `PNJ2K_UPSAMPLE` | Brings subsampled components to the image's size. |
| `PNJ2K_INTERPOLATE` | Interpolates between a subsampled component's samples, where one of those two upsamples it, rather than repeat them. |

The decode flags are bits 0 to 5. Any other bit, an encode flag's
included, gives `PNJ2K_INVALID_ARGUMENT`.

### Pixel formats

The formats are grey, grey and alpha, RGB and RGBA, each in 8 or 16 bits
a channel.

- A format takes as many components as it has channels.
  `PNJ2K_FORMAT_RGBA8` takes one to three as well, as a texture uploaded
  as RGBA wants them: grey is put into red, green and blue, and alpha is
  255 where there is none, as the decode packs the pixels.
- With no format named, one to four components give those formats, 16
  bits deep where any component is deeper than 8.
- Samples are scaled to the format's depth and clamped. A sample that is
  not a whole number, of a lossy component deeper than the format or one
  an interpolating upsampling blends, is rounded once: to the format's
  depth, not to its component's first.
- 16-bit samples are in native byte order. The buffer must be aligned to
  2, and the stride even.
- Components a colour transform joins to those asked for are decoded as
  well, but not output.
- A JP2 file decoded with no components named gives its channels:
  palette indices looked up, channels in the order its channel
  definitions give, and a channel defined as several colours given once
  for each.

### Colour and upsampling

**`PNJ2K_SRGB`** converts sYCC and restricted ICC colour to sRGB, and
grey to sRGB greyscale, using the first colour specification.

- The ICC profiles it supports are monochrome and three-component
  matrix-based input or display profiles.
- Opacity is unchanged.
- Samples are rounded once, to the output format's depth.
- sRGB, greyscale and raw codestreams need no colour conversion.
- It implies `PNJ2K_UPSAMPLE`.

**`PNJ2K_UPSAMPLE`** brings subsampled components to the image size.
Each pixel uses the sample at or before it on the reference grid. Alone,
it does no colour conversion.

**`PNJ2K_INTERPOLATE`** makes either of them interpolate instead of
repeat. Alone, it does nothing.

- A component's samples lie on the reference grid at their index times
  the subsampling, moved by its registration offset (CRG) against the
  first component's. The first component's own samples are the pixels.
- A pixel on a sample takes it.
- A pixel between samples is interpolated linearly from the two about
  it along each axis: in integers, exactly, then rounded once to the
  nearest, a half upwards.
- Past a component's first or last sample, that sample stands.
- A component that a JP2 file's palette looks up holds indices, which
  blended would name a third entry. So it is repeated, unless the
  request names components, which turns the palette off.
- It takes no longer than repeating.
- The reference image ITU-T T.803 Annex G compares a subsampled file
  with repeats samples. So a decode held to its limits leaves the flag
  out.

**Errors.**

| Problem | Status |
|---|---|
| An unsupported colour space | `PNJ2K_UNSUPPORTED` |
| An unreadable profile | `PNJ2K_INVALID_DATA` |
| `PNJ2K_SRGB` with an explicit component selection, or with `pnj2k_decode_planes` | `PNJ2K_INVALID_REQUEST` |

ITU-T T.803 Annex G defines the JP2 reader conversion tests.

### How to parse

`pnj2k_parse_params`. All zero gives the defaults.

| Field | Meaning | 0 means |
|---|---|---|
| `mode` | `PNJ2K_MODE_LENIENT`, or `PNJ2K_MODE_STRICT` to fail with `PNJ2K_STRICT` where lenient mode would warn | lenient |
| `max_width`, `max_height` | the widest and tallest image, in samples on the reference grid | 65535 each |
| `max_area` | the most samples on the reference grid, width times height | 65535 × 65535 |
| `max_components` | the most components | 16384 |
| `max_tiles` | the most tiles | 65535 |
| `max_code_blocks` | the most code-blocks, and the most precincts, in one tile | 2^24 |
| `max_decoded_bytes` | the most memory a decode may take for samples: the output, the working planes, the inverse transform's strips and lines, the code-block decoder's buffers, and what the decoder keeps for each component | 1 GiB |
| `max_layout_bytes` | the most memory the layout of code-blocks, precincts and their tag trees may take, with the contributions its packets add: one tile's for a decode or a reach, every tile's together for an extended codestream | 256 MiB |
| `max_progression_volumes` | the most progression volumes a tile's walk through its packets takes from its POC marker segments | 2387055, the most a conforming codestream gives a tile: a full POC segment of 9361 in each of 255 tile-part headers |

- The limits refuse images too large for the caller with
  `PNJ2K_LIMIT_EXCEEDED`, before anything is allocated for them.
- The volume limit refuses nothing. A tile whose POC segments give more
  volumes is walked through that many, and the decode warns
  `PNJ2K_WARNING_TOO_MANY_VOLUMES`, which strict mode fails on.
- `pnj2k_probe` checks an image against the default limits. A program
  that raises them probes with `pnj2k_probe_with_limits`, handing it the
  same `pnj2k_parse_params`, so that the probe takes what the parse
  takes. Its mode is checked, and changes nothing.

## Codestreams: parse once, decode many

To decode a file more than once, or while it is still arriving, parse it
once into a `pnj2k_codestream` and decode from that.

`pnj2k_codestream_parse` reads the main header and where each
tile-part's packets lie. It keeps no reference to the data. Each call on
the codestream is handed the data again: the same bytes, or a longer
prefix of them. So a buffer that grows as bytes arrive can move between
calls.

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

### Asking about the image

- `pnj2k_codestream_info` fills `max_reduce`, the most levels a decode
  can discard, which a probe cannot know. Its `ht` says whether the
  codestream is an HTJ2K one.
- `pnj2k_codestream_reduce_for` gives the most levels a decode can
  discard and still give an image of at least a size: what to set
  `params.reduce` to for a thumbnail.
- `pnj2k_codestream_image_info` fills an image's width, height, format,
  stride and the `size` a decode of the same parameters needs, without
  decoding. It takes the `stride` it is given as the one asked for, as a
  decode does: zero it before sizing for a longer row.
- `pnj2k_codestream_component` and `pnj2k_codestream_comment` describe
  the components and the comment marker segments. Comments are numbered
  in the order they appear, the main header's before the tile-parts'. A
  comment's bytes last until the codestream is extended, parsed again or
  freed.
- The parse's mode and limits hold for its decodes: `params.parse` is
  ignored.

### When more bytes arrive

A [stream](#streams-decode-a-file-as-it-arrives) makes these calls for
you: the parse, the main header alone, the extends and the next file.
Make them yourself where you need to choose among them.

`pnj2k_codestream_extend` takes a longer prefix of the same file. It
parses the headers again, and resumes at each tile's first incomplete
packet.

- Changes to a tile's parameters, tile-parts or packed-header placement
  make it reread the tile.
- Decodes given exactly that data use the retained packets.
- Changed or shorter input gives `PNJ2K_DATA_MISMATCH`. So parse a new
  file afresh when reusing an input buffer.
- On failure or panic, the existing headers remain, and later decodes
  read the packets again.

### Before the main header is whole

`pnj2k_codestream_parse` gives `PNJ2K_TRUNCATED` until the data holds
the SOT marker that ends the main header, since a longer prefix may hold
more of its segments.

`pnj2k_codestream_parse_main_header` takes the same arguments, and reads
the main header alone, as a codestream of no tile-part. It lets a viewer
show a texture's first bytes at its size:

- It reads the segments the data holds whole.
- Its image info and decodes are those of the image, mid-grey, with
  `PNJ2K_WARNING_TRUNCATED`.
- Its levels and comments are those of the segments read.
- Extend it as any codestream once more bytes come.
- Strict mode refuses it as `PNJ2K_STRICT`.

### The next file

A program decoding one texture after another can keep one codestream for
each decoding thread, instead of allocating and freeing one for each
file. `pnj2k_codestream_parse_again` parses new data in place of a
codestream's previous parse. It keeps the codestream's mode and limits,
and reuses its storage.

It takes the main header again, and parses only what follows it, when:

- the new data is a raw codestream, not JP2;
- it begins with the main header that `pnj2k_codestream_parse_again`
  parsed last, plus the four bytes after it;
- that header fit in 4 KiB, and was read without warnings or PPM marker
  segments.

Also:

- `pnj2k_codestream_parse` and `pnj2k_codestream_parse_main_header` keep
  nothing for this, so the first call after either parses the whole
  header. `pnj2k_codestream_extend` in between leaves what was kept.
- Comments read before the call are no longer valid after it.
- On failure the codestream is left as it was.
- The one-shot `pnj2k_decode` and `pnj2k_decode_planes` keep a small raw
  codestream parse on the decoder, and reuse it in the same way when
  mode and limits match.

## Streams: decode a file as it arrives

To show an image while its file is still being fetched, hand a
`pnj2k_stream` everything that has come so far, each time more arrives,
and decode what it gives:

```c
pnj2k_stream *stream = pnj2k_stream_new(NULL);   /* or parse params */

/* each time more of the file has come: len grows, data may have moved */
if (pnj2k_stream_update(dec, stream, data, len) != PNJ2K_OK) {
    /* stop fetching this file: the decoder's last error says why */
    fprintf(stderr, "%s\n", pnj2k_decoder_last_error(dec));
} else {
    const pnj2k_codestream *cs = pnj2k_stream_codestream(stream);
    if (cs != NULL) {
        pnj2k_codestream_decode(dec, cs, data, len, &params, &image);
    }
}

/* and for the next file: */
pnj2k_stream_reset(stream);

pnj2k_stream_free(stream);
```

The first bytes give no codestream. Once the main header has come, the
image decodes to mid-grey at its size, and then sharper with each
update.

- **Waiting is not a failure.** Data that ends before the main header
  does gives `PNJ2K_OK`, and `pnj2k_stream_codestream` gives NULL. Where
  no more bytes will come and it is still NULL, the file holds no image.
- **`pnj2k_stream_get_state`** says how far the parse has come:
  `PNJ2K_STREAM_WAITING`, `PNJ2K_STREAM_HEADER_ONLY` or
  `PNJ2K_STREAM_PARSED`.
- **The codestream is the stream's.** Pass it to any function that takes
  a `const pnj2k_codestream *`. Don't free it, and ask for it again after
  each update.
- **After a failure** the stream stays as it was, and its codestream
  still decodes. In lenient mode an error in the file is nearly always
  final: stop fetching. If your buffer has grown past what the stream
  took, `pnj2k_stream_parsed_len` says how much of it to hand to a decode
  or a transcode.
- **One stream serves many files.** `pnj2k_stream_reset` keeps the last
  parse's memory, and its main header where the next file begins with the
  same one, as
  [`pnj2k_codestream_parse_again`](#the-next-file) does.
- **Strict mode** judges each update's data as if it were the whole file.
  It never gives the main header alone. It refuses data that ends inside
  the packet data of a tile-part that gives its length, with
  `PNJ2K_STRICT`, until more comes, and waits where the data ends
  anywhere else before the file does.

## Reach

The reach says how much of the codestream some data holds: for each
number of discarded levels, the quality layers whose packets are wholly
present. A program fetching a file in pieces asks for it, to decide
whether the bytes it has are enough:

```c
pnj2k_reach reach;            /* zeroed, struct_size set */
pnj2k_codestream_reach(dec, cs, data, len, &reach);
if (2 < reach.levels && reach.layers[2] > 0) {
    /* a decode discarding 2 levels has at least a layer */
}
```

- `pnj2k_codestream_reach` reads every packet.
- `pnj2k_decoder_reach` gives the reach of the decoder's last decode. A
  decode that discards levels reads a tile's packets only as far as the
  last of the resolutions it keeps. So its reach counts from `first`,
  the levels it discarded, and `complete` says whether it read every
  packet.
- `pnj2k_codestream_layer_ends` gives the length of the prefix that holds
  each quality layer whole at full resolution, to size the next fetch by.
  It writes as many as `capacity` says, and how many there are to
  `count`. The length is the shortest there is, but where the packet
  headers are packed (PPM, PPT), of which a shorter prefix may hold the
  layer too.

## Planes

`pnj2k_decode_planes` and `pnj2k_codestream_decode_planes` return each
requested component's decoded samples. Each plane keeps its component's
own size, precision and signedness, including components deeper than 16
bits.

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

The sample types, which `pnj2k_plane.sample_type` names by a
`pnj2k_sample_type`:

| Component | Samples | With `PNJ2K_FLOAT_PLANES` |
|---|---|---|
| Up to 16 bits | `int32_t` | `float` |
| 17 to 31 bits | `int32_t` | `double` |
| Deeper than 31 bits | `int64_t` | `double` |

- Floating-point samples are unrounded and unclamped.
- A `format`, `PNJ2K_FLIP_ROWS` and `PNJ2K_SRGB` are for pixels: with one
  of them a decode into planes is `PNJ2K_INVALID_REQUEST`, as a decode
  into pixels is with `PNJ2K_FLOAT_PLANES`.
- Samples stay valid until the planes are freed, which does not need the
  decoder.
- `*out` is NULL after every failure.
- With `PNJ2K_UPSAMPLE`, every plane has the image size. With
  `PNJ2K_INTERPOLATE` as well, a sample between a component's own is a
  blend of them, not one the codestream holds.

### Fixed or floating point

Samples of the reversible wavelet are exact. The irreversible wavelet of
components of up to 8 bits runs in 16-bit fixed point, unless
`PNJ2K_FLOATING_POINT` asks for floating point. These run in floating
point either way:

- A component whose packets the decode reads hold data fine enough for
  fixed point's own rounding to count: a quantisation error of under
  about two code values RMS. Most finely quantised whole files are that
  fine. A prefix or a decode of fewer layers is, where what it reads is
  that fine ([behaviour.md, "Fixed or floating
  point"](behaviour.md#fixed-or-floating-point)).
- An image's alpha: the second component of two, or the fourth of four.
- A component the decode synthesises no level of: its lowest resolution
  alone, where `reduce` discards all its levels.
- Every component of an image of 32 by 32 pixels or fewer, at the
  resolution decoded. A region of a larger image keeps fixed point.
- Planes of `PNJ2K_FLOAT_PLANES`.

## Warnings

Warnings say what lenient mode worked around in the last successful
parse, extend or decode on a decoder:

```c
for (size_t i = 0; i < pnj2k_decoder_warning_count(dec); i++) {
    pnj2k_warning w;          /* zeroed, struct_size set */
    pnj2k_decoder_warning(dec, i, &w);
    fprintf(stderr, "%s\n", w.message);
}
```

- `kind` is a `pnj2k_warning_kind`. `offset`, `code` and `tile` are set
  where the kind has them.
- The kinds for JP2 boxes (`PNJ2K_WARNING_MISSING_BOX`,
  `PNJ2K_WARNING_MISPLACED_BOX`, `PNJ2K_WARNING_INVALID_BOX`) give the
  box's type in `code`: its four bytes as a big-endian number.
- A file cut short warns `PNJ2K_WARNING_TRUNCATED`, and decodes to what
  its whole packets give.
- Each warning the library gives has a kind of its own. A library newer
  than the header may give a kind past the last the header names. A
  program reads it as `PNJ2K_WARNING_OTHER`, and the message describes
  it.
- Messages last until the next parse, extend, stream update, reach,
  layer ends, image info or decode on the decoder, or its free.
- A transcoder keeps what a lenient decode of its last successful
  transcode's input warns of, in the same way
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

- A decode checks the token between code-blocks and between transform
  levels.
- A token must outlive the decodes given it.

## Allocators

`pnj2k_decoder_new`, `pnj2k_encoder_new` and `pnj2k_transcoder_new`
take NULL or an allocator. The allocator provides the memory a decoder,
encoder or transcoder hands to the program:

- the pixels of images a decoder allocates;
- the samples of planes, which the decoder copies there;
- an encoder's or a transcoder's codestream bytes.

Their working memory comes from the system allocator.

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

What the library asks of an allocator:

- `allocate` returns NULL, or `size` bytes aligned to `align`
  (`PNJ2K_ALIGNMENT`, 16). `size` is never 0.
- A NULL ends the call with `PNJ2K_OUT_OF_MEMORY`.
- Memory off the alignment is given back to `deallocate`, and ends the
  call with `PNJ2K_INVALID_ARGUMENT`.
- `deallocate` is given back the size and alignment `allocate` was asked
  for.
- `allocate` runs on the calling thread, `deallocate` on whichever
  thread frees.
- Neither may unwind. Neither may call a pnj2k function on the decoder,
  encoder, transcoder or planes whose call it runs in.
- Both must work for as long as anything they allocated lives.

The decoder, encoder or transcoder keeps a copy of the struct.

**Freeing.** Images and buffers whose memory came from the program's own
allocator may be freed by the program instead of `pnj2k_image_free` or
`pnj2k_buffer_free`, given the size in their `capacity`. Planes need
`pnj2k_planes_free`.

**Alignment.** Whichever allocator gave it, the memory handed to the
program is aligned to `PNJ2K_ALIGNMENT`, 16 bytes: an image's pixels, a
plane's samples, and an encoder's or a transcoder's codestream bytes.

**Planes and memory.**

- A plane is copied while the decode still holds it, and let go once it
  is copied. So the planes, and the largest of them again, are held at
  once. That counts toward `max_decoded_bytes`. Where it is more, the
  decode gives `PNJ2K_LIMIT_EXCEEDED` before it asks the allocator for a
  plane.
- A decode into planes from the system allocator hands out the planes
  it decoded, with no copy. The exception is a plane whose samples do
  not lie on `PNJ2K_ALIGNMENT`: that one is copied to memory that does,
  and counted the same way. It is a plane of one or two samples, since
  the allocators of 64-bit Windows, glibc and macOS place every block on
  that alignment, and mimalloc every block of more than 8 bytes.

## Encoding

`pnj2k_encode` writes an image of interleaved channels (1 to 16) as a
codestream or a JP2 file.

All zeros but `struct_size` in `pnj2k_encode_params`, or NULL, give
Part 1's defaults (`PNJ2K_PRESET_PART1`):

- one tile;
- 5 decomposition levels of the 9/7 wavelet, or the 5/3 with
  `PNJ2K_ENCODE_REVERSIBLE`;
- 64x64 code-blocks;
- the colour transform, where the first three components allow it;
- LRCP progression;
- one quality layer of every pass;
- a raw codestream.

`pnj2k_codestream_params` and `pnj2k_jp2_params` change what the preset
does not fix. The bytes come from the encoder's allocator and carry
their release function, so freeing them needs no encoder:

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

### The `PNJ2K_PRESET_SECOND_LIFE` preset

Set `preset` to `PNJ2K_PRESET_SECOND_LIFE` for the upload profile used
by Second Life and OpenSim viewers:

- one tile, LRCP, 64x64 code-blocks, and 5 decomposition levels at every
  image size;
- quality-layer targets of 600 and 2000 bytes, then four times larger,
  up to an eighth of the raw image;
- error weighted by contrast sensitivity for texels seen close up, at
  half strength (each weight's square root), with alpha's error counted
  one and a half times colour's. A `weighting` set with the preset is
  applied at that half strength too. Neither the strength nor alpha's
  weight has a field;
- no quality cap: each layer is filled to its size.

For an RGBA image with alpha 255 everywhere, the preset writes three
components. Layer targets still use the original four-channel image
size.

Programs built for ABI 2 must select this preset explicitly to keep the
behaviour of their previously zeroed parameter structs
([Upgrading](#abi-3)):

```c
params.preset = PNJ2K_PRESET_SECOND_LIFE;
params.flags = PNJ2K_ENCODE_FLIP_ROWS;         /* rows bottom to top */
params.content = PNJ2K_CONTENT_COLOUR;
params.comment = "uploaded";
```

### Encode parameters

The fields of `pnj2k_encode_params` apply over either preset. Zero takes
the preset's value.

| Field | Does |
|---|---|
| `comment` | a comment marker segment's text: NUL-terminated UTF-8, written in ISO/IEC 8859-15 (Latin-9) as its registration says. NULL for none. |
| `flags` | the encode flags below |
| `content` | `PNJ2K_CONTENT_COLOUR`; `PNJ2K_CONTENT_DATA` for packed maps (no colour transform, equal weights); `PNJ2K_CONTENT_NORMAL` for normal maps (renormalised when resized; lossless with a colour transform selected by estimated encoded size) |
| `weighting` | `PNJ2K_WEIGHTING_DEFAULT` (the preset's), `_OFF`, `_CHROMA`, or `_DISTANCE` with `pixels_per_degree` above 0 |
| `resize_width`, `resize_height` | resize first: colour in linear light, normals renormalised; by nearest pixels where a palette looks up a component, its samples being indices |
| `rate` | Second Life's layer schedule, its last lossy layer this fraction of the raw image: above 0 and at most 1, and at least 600 bytes. 0 for the preset's layers. |
| `quality_cap` | the estimated mean squared error per sample at which to stop adding passes, in 8-bit code values, above 0. 0 for no cap, the default of either preset. The cap is colour's: an image's alpha (the second component of two, or the fourth of four) takes passes up to each layer's size. |
| `preset` | `PNJ2K_PRESET_PART1` or `PNJ2K_PRESET_SECOND_LIFE` |
| `threads` | the threads to spread the encode over, the caller's among them, at most as many as the machine runs at once. The bytes are those an encode on the caller's thread alone gives. The encoder starts them for each encode, or with the `parallel` feature keeps them in a pool. What those past the first reserve counts against what the image allows ([Threads](#encodes-on-threads)). 0 or 1 for the caller's thread alone. |
| `codestream` | a `pnj2k_codestream_params`, or NULL for the preset's |
| `jp2` | a `pnj2k_jp2_params` to write a JP2 file, or NULL for a raw codestream |
| `pool` | a `pnj2k_pool` whose threads the encode spreads over, shared with every decode and encode given it. `threads` is then the most of them it takes, 0 for all ([Sharing threads between decoders](#sharing-threads-between-decoders)). NULL for the encoder's own. |

The encode flags:

| Flag | Effect |
|---|---|
| `PNJ2K_ENCODE_REVERSIBLE` | Lossless: the 5/3 wavelet, the reversible colour transform, every pass. |
| `PNJ2K_ENCODE_FLIP_ROWS` | Rows bottom to top. |
| `PNJ2K_ENCODE_PACKET_LENGTHS` | PLT marker segments, added to the codestream's markers. |
| `PNJ2K_ENCODE_FILL_TRANSPARENT` | Fills the colour under alpha 0 from its neighbours, palette indices copied whole from one. |

The encode flags are bits 16 to 19, apart from the decode flags. An
encode refuses `PNJ2K_FLIP_ROWS`, and a decode `PNJ2K_ENCODE_FLIP_ROWS`,
with `PNJ2K_INVALID_ARGUMENT`.

### Codestream parameters

Each member of `pnj2k_codestream_params` counts only where `fields`
names it. That way 0 is a value where it is one: no levels, or an
origin of 0.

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
| `PNJ2K_CS_WEIGHTING_STRENGTH` | `weighting_strength` | how strongly `weighting` is applied, from 0 to 1: 1 in Part 1's preset, 0.5 in Second Life's |
| `PNJ2K_CS_ALPHA_WEIGHT` | `alpha_weight` | how many times alpha's error counts against colour's, from 1/64 to 64: 1 in Part 1's preset, 1.5 in Second Life's |
| `PNJ2K_CS_DROP_OPAQUE_ALPHA` | `drop_opaque_alpha` | whether an alpha opaque everywhere is left out, as Second Life's preset leaves it out |

**HT code-blocks.** `PNJ2K_BLOCK_HT` in `block_style` codes the
code-blocks with the block coder of High-Throughput JPEG 2000 (ITU-T
T.814) in place of Part 1's.

- The codestream is then an HTJ2K one, and a JP2 header around it makes
  a JPH file.
- Of the other `PNJ2K_BLOCK_*` flags, it takes only
  `PNJ2K_BLOCK_VERTICALLY_CAUSAL`.
- Over several quality layers, its code-blocks are written as `ht_sets`
  says:
  - `PNJ2K_HT_SETS_SINGLE`, the default, sends each code-block's one HT
    set whole in one layer, which every HTJ2K decoder reads.
  - `PNJ2K_HT_SETS_MULTIPLE` lets a layer add refinement passes or send
    another set. This brings each layer nearer the best image for its
    size, but few decoders read it.

**Arrays and checks.**

- An array of structs (`layers`, `components`, ...) is read with the
  first struct's `struct_size` as its stride, which every struct must
  give.
- A field bit, enumeration value or flag the library does not know, and
  a value its type cannot hold, are `PNJ2K_INVALID_ARGUMENT`.
- A value the encoder refuses (levels past 32, a layer count of 0, a
  profile's restriction) is `PNJ2K_INVALID_REQUEST`, its message naming
  it.

### JP2 files

`pnj2k_jp2_params` describes the JP2 header.

- A zeroed struct selects sRGB for three or more colour channels, and
  greyscale for fewer, with no optional metadata.
- An image of more channels than its colour space has colours always
  gets a channel definition box, which T.800 I.5.3.6 requires. With no
  `channels` given, the box gives the colours in order, and the rest of
  unspecified type.
- To choose the colour specification, set `enumerated` to 16, 17 or 18,
  or supply a restricted ICC profile through `icc` and `icc_len`.
- `palette_columns`, `palette_values` and `mapping` define a palette and
  its component mapping.
- `channels` defines channel roles and associations.
- Resolution fields and `PNJ2K_JP2_COLOURSPACE_UNKNOWN` control the
  remaining metadata.
- Layer byte targets cover the codestream. JP2 boxes add to it.

### Deeper samples and planar images

- `pnj2k_source.bits` of 9 to 16 takes rows of `uint16_t`, one component
  of that precision a channel. 0 or 8 takes bytes.
- `pnj2k_encode_components` takes a planar image: a `pnj2k_components`
  giving the image's area on the reference grid, and an array of
  `pnj2k_component_source`. Each component's samples are `uint8_t`,
  `uint16_t`, `int32_t` or `int64_t`, at its own size, precision (1 to
  38 bits), signedness and subsampling. A decoded plane's integer samples
  go back in by copying the plane's fields, `sample_type` among them. The
  encoder refuses `PNJ2K_FLOAT_PLANES`' floating-point samples.
- Resizing and filling under alpha take 8-bit interleaved images only.
  An opaque alpha channel of other images is kept.

### Checks

- The encoder checks `out` first. If both `out.data` and `out.release`
  are set, the buffer still holds library-owned bytes, and encoding
  returns `PNJ2K_INVALID_ARGUMENT`. Call `pnj2k_buffer_free` before
  reusing that buffer.
- On failure, `out` is unchanged.
- A source is checked as an output buffer is. Its `stride`, 0 for packed
  rows, must hold a row, and `size` its rows, or the encode gives
  `PNJ2K_INVALID_IMAGE`. A stride whose rows would run past any buffer
  gives `PNJ2K_INVALID_ARGUMENT`.

### Resizing

`pnj2k_resize` resizes as an encode would, into a buffer of the
caller's, for programs that keep the resized image:

- colour in linear light, normal maps renormalised, data as it is;
- it takes 8-bit rows;
- it sets the image's `width`, `height` and `stride`, and its `format`
  for one to four channels (0 for more);
- the output's rows are `width` pixels of the source's channels,
  `stride` bytes apart (0 for packed).

The output is checked before the resize:

| Status | Why |
|---|---|
| `PNJ2K_BUFFER_TOO_SMALL` | the stride is shorter than a row, or `size` smaller than the rows |
| `PNJ2K_INVALID_ARGUMENT` | NULL pixels, pixels a decode allocated, a stride whose rows would run past any buffer, a buffer overlapping the source, an unknown `content` |
| `PNJ2K_INVALID_IMAGE` | a source the encoder cannot take |
| `PNJ2K_INVALID_REQUEST` | rows deeper than 8 bits, or a size of no samples or more than 32768 per side |

## Transcoding

`pnj2k_transcode` turns a Part 1 codestream into an HTJ2K one (ITU-T
T.814), and a JP2 file into a JPH file of the same header, without
decoding to pixels.

How it works: each code-block's passes are decoded to the quantised
magnitudes they give, and coded again with the HT block coder. The
wavelet, quantisation, tiles, precincts and progression stay as they
are. So the output decodes to the samples the input decodes to, and
decodes several times as fast.

- The transcode takes a codestream that `pnj2k_codestream_parse` made,
  with the data it was parsed from or a longer prefix of it. A prefix
  gives the quality layers it holds whole.
- An input that is HTJ2K already, an HTJ2K codestream or a JPH file,
  passes through as it is.
- A transcoder, like an encoder, keeps its working memory from one
  transcode to the next of the same parameters, and is used by one
  thread at a time.
- The bytes come from its allocator and carry their release function,
  so freeing them needs no transcoder.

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

A program that only transcodes needs no decoder and no codestream:
`pnj2k_transcode_data` takes the file's bytes, with parse parameters or
NULL, and keeps the message of a parse that fails on the transcoder.

```c
pnj2k_transcoder *tr = pnj2k_transcoder_new(NULL);
pnj2k_buffer out = PNJ2K_INIT(pnj2k_buffer);
if (pnj2k_transcode_data(tr, data, len, NULL, NULL, &out, NULL) == PNJ2K_OK) {
    /* out.data, out.len */
    pnj2k_buffer_free(&out);
}
pnj2k_transcoder_free(tr);
```

### Transcode parameters

`pnj2k_transcode_params`. All zero, or NULL, gives the defaults.

| Field | Meaning | 0 means |
|---|---|---|
| `layers` | a `pnj2k_transcode_layers` (below) | one layer |
| `magnitude_bound` | the MAGB parameter B, 8 to 74, to hold the HT cleanup magnitudes to, as a decoder that claims that bound (T.814 8.7.3, T.803's MMAGB) reads them. It drops as few of each code-block's last passes as that takes. | no bound but the codestream's |
| `threads` | the threads to spread the transcode over, the caller's among them, at most as many as the machine runs at once. The bytes are those a transcode on the caller's thread alone gives. They are started for each transcode or, with the `parallel` feature, kept in a pool. | the caller's thread alone (0 or 1) |
| `pool` | a `pnj2k_pool` whose threads the transcode spreads over, shared with decodes, encodes and other transcodes. `threads` is then the most of them it takes, 0 for all ([Sharing threads between decoders](#sharing-threads-between-decoders)). | the transcoder's own threads (NULL) |

The `layers` values:

| Value | Output |
|---|---|
| `PNJ2K_TRANSCODE_LAYERS_ONE` | One layer: each code-block's passes in its precinct's first packet. The fewest packets. |
| `PNJ2K_TRANSCODE_LAYERS_KEPT` | The input's layers and packets, each code-block's one HT set in the layer of its last cleanup pass: the transcoding of T.814 8.8. |
| `PNJ2K_TRANSCODE_LAYERS_EXACT` | The input's layers and packets, each decoding to what the input's does. A code-block takes another HT set where a layer takes it past the one it has. This takes a codestream of many layers to several times its bytes, and some decoders do not read it. |

### The report

`report`, which may be NULL, is filled when the transcode succeeds. Its
`struct_size` is checked before the transcode begins. It gives:

- the quality layers the input held whole (`layers_held`), and those
  written (`layers`). A prefix of an HTJ2K input passes through whatever
  it holds, so its `layers_held` may be 0, and its `layers` are those its
  headers give;
- the code-blocks that held a coding pass;
- the passes the bound dropped, and the code-blocks that lost one;
- the HT sets written beyond one a code-block;
- the code-blocks of which a layer of `PNJ2K_TRANSCODE_LAYERS_EXACT`
  decodes otherwise than the input's;
- the bound B that the output's CAP marker segment gives: the least that
  holds every cleanup pass written;
- `repairs`: what the transcode repaired or carried ([below](#damaged-input)).

### Damaged input

The transcode keeps the codestream's mode.

- **Strict.** A codestream parsed in strict mode is refused,
  `PNJ2K_STRICT`, wherever a strict decode of it is refused. The message
  names the warning.
- **Lenient.** A codestream parsed in lenient mode is transcoded
  wherever a lenient decode of it succeeds, whatever that decode works
  around. The output decodes, at every resolution and every layer the
  transcode keeps, to the samples the decode gives there.

In lenient mode, each flaw is either repaired or carried:

- **Repaired:** a flaw with a pixel-free repair is repaired, and the
  output conforms. A strict decode reads it with no warning.
- **Carried:** a flaw with no such repair is carried into the output. A
  lenient decode then reads the output as it reads the input, and a
  strict decode refuses it.

`repairs` says which, each a flag of its own bit. These are the Rust
API's `Repairs`.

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

- Bit 12 (`1 << 12`) is reserved.
- `repairs & PNJ2K_TRANSCODE_CARRIED` is not zero where something was
  carried, or an HTJ2K input passed through.
- Each flag keeps its bit from release to release. A library newer than
  the header may set one the header does not name.
- The header describes each flag in full.

### Errors

- The codestream's limits hold, and its `max_decoded_bytes` bounds what
  the transcode writes as well.
- `PNJ2K_INVALID_REQUEST` refuses a prefix that holds no layer whole,
  which a later prefix may hold, unless it is of an HTJ2K input, and a
  bound outside 8 to 74. A bound past 255, past the field's range, is
  `PNJ2K_INVALID_ARGUMENT` instead.
- `PNJ2K_UNSUPPORTED` refuses what the Rust API lists, such as a
  code-block of more bit-planes than the decoder holds, and in a strict
  transcode a region-of-interest shift past 37.
- A transcode cannot be cancelled.
- `out` is checked first, as an encode checks it ([Checks](#checks)): a
  buffer still holding the library's bytes is `PNJ2K_INVALID_ARGUMENT`.
- A failure leaves `out` and `report` as they were, and keeps a message
  that `pnj2k_transcoder_last_error` returns.

### Warnings from a transcode

A transcode that succeeded keeps what a lenient decode of the input
warns of, of the layers the transcode keeps, in the order the decode
gives them. Read them as a decoder's are ([Warnings](#warnings)), with
`pnj2k_transcoder_warning_count` and `pnj2k_transcoder_warning`. For
example, a prefix warns `PNJ2K_WARNING_TRUNCATED`, and a colour
transform of one component warns
`PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED` beside
`PNJ2K_TRANSCODE_COLOUR_TRANSFORM`.

- A strict transcode keeps none.
- A tile's warnings of its code-blocks come in the order the tile lays
  the blocks out. That may put two kinds the other way round from a
  decode.
- The message and the warnings last until the next transcode on the
  transcoder, or its free.

## Threads

| Object | Rule |
|---|---|
| `pnj2k_decoder` | One thread at a time. A program makes one for each thread that decodes. It keeps its working memory between decodes. |
| `pnj2k_encoder` | One thread at a time, as a decoder. It keeps its working memory between encodes, including a block coder for each thread its encodes have spread over. |
| `pnj2k_transcoder` | One thread at a time, as an encoder. It keeps its working memory between transcodes, including a code-block decoder and an HT block coder for each thread its transcodes have spread over. |
| `pnj2k_codestream` | Any number of threads may decode from, transcode, ask the reach of, or query (`_info`, `_component`, `_comment`, `_image_info`) one codestream at once. `pnj2k_codestream_extend`, `pnj2k_codestream_parse_again` and `pnj2k_codestream_free` need it alone. |
| `pnj2k_stream` | One thread at a time to update, reset or free, with no other thread using its codestream. Between those, its codestream is shared as any other. |
| `pnj2k_cancel` | Any thread may raise or reset a token while decodes that were given it run. |
| `pnj2k_pool` | Any number of decoders, encoders and transcoders, each on its own thread, decode, encode and transcode on one pool at once. Free it once no decode, encode or transcode given it runs. |
| `pnj2k_planes` | An opaque handle: read from any number of threads, and freed once, on any thread, which then runs `deallocate`. |
| `pnj2k_image`, `pnj2k_buffer` | Plain memory: the program's to share. Freed on any thread, which then runs `deallocate`. |

Objects may be freed on any thread. Returned objects can outlive the
decoder, encoder or transcoder that created them, provided their
allocator remains valid, as [Allocators](#allocators) describes.

### Sharing threads between decoders

A decode spread over threads (`pnj2k_decode_params.threads`) runs them
on its decoder's own threads. So a program with eight decoders that each
ask for sixteen threads can run 128 at once. A program that decodes on
several threads makes one pool instead, and names it in every decode:

```c
pnj2k_pool *pool = pnj2k_pool_new(0);   /* as many threads as the machine runs */

/* on each decoding thread, with its own decoder: */
params.pool = pool;
params.threads = 0;                     /* up to all of the pool's */
status = pnj2k_decode(dec, data, len, &params, &image);

pnj2k_pool_free(pool);                  /* once no decode is using it */
```

- The decodes then run no more threads between them than the pool has,
  and one decode takes up the threads the others leave idle.
- `threads` is the most of the pool's threads the decode spreads over: 0
  for all of them, 1 for the caller's thread alone.
- Output, warnings and errors are those of a decode on one thread, as
  ever.

How a pool runs depends on the crate's `parallel` feature:

- **With the feature**, the pool keeps its threads. The calling thread
  decodes too: it runs the job that writes the output, which can finish
  the decode alone, and hands the decode's other jobs to the pool. The
  pool's threads take them up as they come free. So a decode starts at
  once however busy the pool is, and is never stuck behind other
  decodes' jobs. A decode whose code-blocks code too few bytes to repay
  other threads, as most small textures and early prefixes do, runs on
  the calling thread alone and hands the pool nothing.
- **Without the feature**, a pool is a count of threads its decodes may
  start between them. Each decode starts what is spare when it begins,
  up to what it asks for, and runs on its caller's thread alone when
  none is.
- Either way, the library starts no thread a program did not ask for. A
  decode with no pool and no `threads` runs on its caller's thread.

`pnj2k_pool_free` waits for the threads the pool kept to end, and so do the
`_free` functions of a decoder, an encoder and a transcoder that kept
threads of their own. So a program can unload the library once every object
is freed. On Windows, don't call them from a DLL's `DllMain`, or from what
runs there, such as the destructor of a DLL's global object: a thread can't
end while that runs, so the call can hang.

**Sizing a pool.** A pool that keeps its threads is best made of as many
as the machine runs at once, which 0 asks for. A decode's threads with
no code-block to decode wait for its transform, rather than take up
another decode's work. So a program with about as many decoders at work
as the pool has threads decodes more by giving each a `threads` of 2 to
4 than by letting each ask for the whole pool.

### Encodes on threads

An encode spreads over threads as a decode does, and takes the same
pools:

- `pnj2k_encode_params.threads` asks for threads of the encoder's own.
- `pnj2k_encode_params.pool` names a pool to share, with decodes as well
  as other encodes.
- The bytes are those of an encode on the caller's thread, whatever the
  threads.

| On the threads | On the caller's thread |
|---|---|
| Reading the image in, transforming it, and coding its code-blocks | Laying out its layers, and writing its codestream |

An image with little to code, such as a colour one of about a hundred
pixels a side, is encoded on the caller's thread alone. An encode's
threads wait for nothing, so encodes that share a pool give each other
nothing to wait for either.

**Memory.** What an encode's threads past the first reserve counts
against what the image allows its tile layouts: 16 bytes a sample plus
64 MiB. That is the magnitudes of its largest code-block for each thread
that codes, and the wavelet's working memory, a component's samples
again, for each thread that transforms.

- For example, sixteen threads add 8 MiB to the 0.1 MiB a megapixel
  texture lays out, of the 112 MiB it is allowed.
- An encode whose layouts come near the allowance, which takes
  code-blocks or precincts of a few samples, is `PNJ2K_LIMIT_EXCEEDED`
  on many threads where it is taken on few.
- On one thread, an encode counts what it counted before `threads` was
  a field.

### Transcodes on threads

A transcode spreads over threads as an encode does, with
`pnj2k_transcode_params.threads` and `pnj2k_transcode_params.pool`. The
bytes are those of a transcode on the caller's thread.

| On the threads | On the caller's thread |
|---|---|
| Decoding each tile's code-blocks and coding them again | Reading the packet headers, and writing the packets and marker segments |

A tile of fewer than about 32,000 samples is transcoded on the caller's
thread alone.

**Memory.** What each thread past the first reserves counts against the
codestream's `max_decoded_bytes`, as a decode's code-block decoders do.
That is a code-block decoder's buffers and the magnitudes of the largest
code-block. So a transcode is `PNJ2K_LIMIT_EXCEEDED` on many threads
only where that limit is below a few hundred kilobytes a thread.

## Statuses

| Status | Meaning |
|---|---|
| `PNJ2K_OK` | success |
| `PNJ2K_NOT_JPEG2000` | neither a codestream nor a JP2 file |
| `PNJ2K_TRUNCATED` | the data ends before the main header does |
| `PNJ2K_INVALID_DATA` | a header holds a value the standard does not allow |
| `PNJ2K_UNSUPPORTED` | outside Part 1, or outside what pnj2k decodes or transcodes |
| `PNJ2K_LIMIT_EXCEEDED` | the image is larger than the limits allow, or the pixels or planes the decoder would allocate for the caller are; or an encode's parameters ask more memory or work than its image allows |
| `PNJ2K_INVALID_REQUEST` | components, levels or a format the codestream cannot give; encode parameters outside Part 1's limits or that do not fit the image, the message naming which; a comment with a character Latin-9 does not have or of over 65531 characters; a size to resize to out of range; a transcode of a prefix that holds no layer whole, or to a magnitude bound outside 8 to 74 |
| `PNJ2K_DATA_MISMATCH` | not the data the codestream was parsed from, or a longer prefix of it |
| `PNJ2K_STRICT` | strict mode met something lenient mode works around |
| `PNJ2K_CANCELLED` | the token was raised |
| `PNJ2K_INVALID_ARGUMENT` | a NULL pointer, a wrong `struct_size`, a `reserved` field set, an unknown value or flag, a stride whose rows run past any buffer, a struct still holding memory the library allocated, a comment that is not UTF-8 |
| `PNJ2K_BUFFER_TOO_SMALL` | an output buffer or its stride is too small |
| `PNJ2K_OUT_OF_MEMORY` | an allocator returned NULL: the program's, or the system's for memory handed to the program, for a decode's samples, working planes and tile layouts, or for an encode's or a resize's working memory |
| `PNJ2K_INTERNAL` | a bug in pnj2k, caught; the decoder, encoder or transcoder is reset |
| `PNJ2K_INVALID_IMAGE` | what was handed in to encode or resize is no image: no samples, a side over 32768, other than 1 to 16 channels, a source buffer or stride too short, components that do not fit it, a sample outside its precision |

## Upgrading from an earlier ABI

Each ABI version changed something a program built for the one before
may rely on. A program built against an earlier header checks what
changed since.

### ABI 7

**What changed.** `pnj2k_sample_type` names the sample types of both
`pnj2k_plane.sample_type` and `pnj2k_component_source.sample_type`, with
new values, and `pnj2k_source_samples` is gone. The two fields used to
number the types apart. So a decoded plane's `sample_type` copied to a
component source meant another type, and an 8-bit plane was encoded, with
success, as another picture.

| Samples | ABI 7, either field | ABI 6, a plane | ABI 6, a source |
|---|---|---|---|
| `uint8_t` | `PNJ2K_SAMPLES_U8`, 0 | | `PNJ2K_SOURCE_U8`, 0 |
| `uint16_t` | `PNJ2K_SAMPLES_U16`, 1 | | `PNJ2K_SOURCE_U16`, 1 |
| `int32_t` | `PNJ2K_SAMPLES_I32`, 2 | `PNJ2K_SAMPLES_I32`, 0 | `PNJ2K_SOURCE_I32`, 2 |
| `int64_t` | `PNJ2K_SAMPLES_I64`, 3 | `PNJ2K_SAMPLES_I64`, 1 | `PNJ2K_SOURCE_I64`, 3 |
| `float` | `PNJ2K_SAMPLES_F32`, 4 | `PNJ2K_SAMPLES_F32`, 2 | |
| `double` | `PNJ2K_SAMPLES_F64`, 5 | `PNJ2K_SAMPLES_F64`, 3 | |

**A program built for ABI 6** that reads planes is built again, its names
unchanged. One that encodes components writes `PNJ2K_SAMPLES_` where it
wrote `PNJ2K_SOURCE_`. Those values are the same, and a zeroed
`sample_type` still means `uint8_t`.

**Statuses.** Some failures of an encode or a resize moved from
`PNJ2K_INVALID_REQUEST`, so that a program can tell them apart:

| What failed | ABI 7 |
|---|---|
| the image handed in: a short buffer or stride, its channels or components, a sample outside its precision | `PNJ2K_INVALID_IMAGE`, 14, which is new |
| parameters that ask more memory or work than the image allows | `PNJ2K_LIMIT_EXCEEDED` |

**Decode parameters that did nothing are refused**, as
`PNJ2K_INVALID_REQUEST`: a `format` or `PNJ2K_FLIP_ROWS` in a decode into
planes, and `PNJ2K_FLOAT_PLANES` in one into pixels or in an image info.
Leave them out. An image info also fails where `reduce` passes the levels
of a tile the decode would come to, which only the decode found.

**`PNJ2K_ENCODE_NO_QUALITY_CAP` is gone.** It asked for what has been the
default since ABI 6: leave `quality_cap` 0.

**New in ABI 7**, and nothing to change for: `PNJ2K_INIT`,
`pnj2k_transcode_data`, `pnj2k_codestream_layer_ends`,
`pnj2k_codestream_reduce_for`, the `pnj2k_stream_` functions,
`pnj2k_info.ht`, in a byte that was `reserved` and written zero, and
`pnj2k_codestream_params`' `drop_opaque_alpha`, `weighting_strength` and
`alpha_weight`.

### ABI 6

**What changed.** A `quality_cap` of 0 under `PNJ2K_PRESET_SECOND_LIFE`
means no cap, every layer filled to its size. It used to mean the
profile's own cap of 0.5. The profile's weighting changed as well: it is
applied at half strength, whichever `weighting` is set, and alpha's
error counts one and a half times colour's. So the profile's codestreams
are not those of ABI 5.

**A program built for ABI 5** that wants the old cap sets `quality_cap`
to 0.5. One that set `PNJ2K_ENCODE_NO_QUALITY_CAP` gets what it got.

**Within ABI 6**, `pnj2k_encode_params` gained `threads`, in the four
bytes that were `reserved` and had to be zero, and `pool`, at its end. A
program built against the header before them passes zero and a struct of
72 bytes, and encodes on its caller's thread as it did. One that named
the field writes `threads` where it wrote `reserved`.

### ABI 5

**What changed.** A decode that discards levels reads no packet after
the last of the resolutions it keeps. So it reports its reach
differently:

- `pnj2k_reach.first`, once a reserved byte, gives the first entry of
  `layers` that means anything: the levels discarded. The entries before
  it are 0.
- `complete` is false where a packet went unread.

**A program built for ABI 4** that read a reduced decode's reach for
fewer discards asks `pnj2k_codestream_reach` instead.

### ABI 4

**What changed.** A decode with no flag set runs the irreversible wavelet
of components of up to 8 bits in 16-bit fixed point. The flag of value
2, once `PNJ2K_FIXED_POINT`, is now `PNJ2K_FLOATING_POINT`.

**A program built for ABI 3** that set the flag now sets nothing. One
that did not sets `PNJ2K_FLOATING_POINT` to keep floating point.

### ABI 3

**What changed.** A zeroed `pnj2k_encode_params` means Part 1's
defaults. It used to mean Second Life's upload profile.

**A program built for ABI 2** sets `preset` to
`PNJ2K_PRESET_SECOND_LIFE` to keep the profile.

## Not in the C API

The C API reaches every option of a decode request, every limit, the
probe, parse, extend, streams, reach, comments, components and planes,
every codestream option of the encoder, the JP2 writer's options,
resizing, every option of the transcoder, and pools. It does not reach
these parts of the Rust API:

- **A JP2 or JPH file's header as read** (`Codestream::jp2_header`): its
  colour specifications and an ICC profile's bytes, palette, component
  mapping, channel definitions and resolutions. `pnj2k_info.jp2` says
  only that the data is a JP2 file. So a C program converts colour
  through `PNJ2K_SRGB` or not at all, cannot tell opacity from colour by
  the channel definitions, and reads no resolution.
- **Parts of the main header's summary** (`Info`): the code-block style
  flags, the precinct sizes, and the SOP and EPH flags of its coding
  style (`code_block_style`, `precincts()`, `sop`, `eph`), and the
  profile numbers a PRF or CPF marker segment gives (`profile_number`,
  `corresponding_profile`). `pnj2k_info` has the rest, and of the
  code-block style flags HT's, as `ht`.
- **The component registration offsets read**
  (`Codestream::registration`). An encode writes them
  (`PNJ2K_CS_REGISTRATION`).
- **An interleaved source's origin on the reference grid**
  (`ImageRef::offset`, `ImageRef16::offset`). `pnj2k_source` has none,
  though planar components have `x0` and `y0`.
- **One encoder option:** `comment_bytes`, a comment registered as text
  whose bytes are not UTF-8. C's text comments are UTF-8.
- **A name for `Weighting::NEAR`**, the preset's weighting. A C program
  sets it as `PNJ2K_WEIGHTING_DISTANCE` with `pixels_per_degree`
  17.453293.

[cargo-c]: https://github.com/lu-zero/cargo-c
[mimalloc]: https://github.com/microsoft/mimalloc
