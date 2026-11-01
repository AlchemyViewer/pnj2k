# The C API

`pnj2k-capi` gives C and C++ programs the decoder (probing, parsing,
decoding into a buffer of the caller's or into planes, warnings, reach and
cancellation) and the encoder, which writes Second Life's upload profile.
`include/pnj2k.h` holds every declaration and documents each; this page
says how they fit together.

## Building and linking

    cargo build --package pnj2k-capi --release

writes `target/release/pnj2k_capi.lib` (Windows) or `libpnj2k_capi.a`, the
static library, and the shared library beside it. A static link also needs
the system libraries Rust's standard library uses, which rustc lists for the
platform it targets:

    rustc --crate-type=staticlib --print=native-static-libs --crate-name=empty - < /dev/null

[cargo-c] installs the library as `pnj2k` with its header and a pkg-config
file, which lists them too:

    cargo cinstall --package pnj2k-capi --release --prefix /usr/local
    cc app.c $(pkg-config --cflags --libs --static pnj2k)

`cargo xtask c-test` builds `crates/pnj2k-capi/ctest/pnj2k_test.c`, a
program that calls every function, against the static library and runs it.

## The ABI

Before anything else, a program checks that the library implements the ABI
its header describes:

```c
if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
    /* built against another pnj2k: do not call it */
}
```

`PNJ2K_ABI_VERSION` increases with every change that would break a program
built against an earlier header. Adding a function, an enumeration value or
a field at the end of a struct does not.

## Conventions

- **Every struct opens with `struct_size`**, which the caller sets to its
  `sizeof` before passing it, for structs the library reads and those it
  fills alike. A library newer than the program reads and writes only the
  fields the program's struct has; one older than the program refuses a
  struct whose fields it does not know unless they are zero, and zeroes
  those of a struct it fills. Zeroing a struct and setting `struct_size` is
  how to start one: zero is every field's default.

  ```c
  pnj2k_decode_params params;
  memset(&params, 0, sizeof params);
  params.struct_size = sizeof params;
  ```

- **Fields that hold an enumeration's value are `uint32_t`**: assign the
  enumerators (`params.format = PNJ2K_FORMAT_RGBA8;`).
- **Functions that can fail return a `pnj2k_status`.** `PNJ2K_OK` is 0.
  Those that take a decoder keep a message describing the failure, which
  `pnj2k_decoder_last_error` returns until the next call on that decoder;
  `pnj2k_status_message` gives a static description of a status.
- **Every pointer is checked.** NULL where a pointer is needed, a
  `struct_size` the library does not take, an enumeration value it does not
  know or unknown flags give `PNJ2K_INVALID_ARGUMENT`. Functions that free
  ignore NULL. A pointer that is not NULL must be valid: the library cannot
  tell.
- **No panic crosses the boundary.** A panic inside the library, which is a
  bug, returns `PNJ2K_INTERNAL` and resets the decoder it happened in, which
  can be used again. The library aborts only where Rust does, when the
  system allocator fails.
- **Data is borrowed, never kept.** Each call is handed the bytes it reads;
  nothing holds on to them after it returns.

## Threads

| Object | Rule |
|---|---|
| `pnj2k_decoder` | One thread at a time. A program makes one for each thread that decodes; it keeps its working memory between decodes. |
| `pnj2k_encoder` | One thread at a time, as a decoder. |
| `pnj2k_codestream` | Any number of threads may decode from, probe, or ask the reach of one codestream at once. `pnj2k_codestream_extend` needs it alone. |
| `pnj2k_cancel` | Any thread may raise or reset a token while decodes that were given it run. |
| `pnj2k_planes`, `pnj2k_image`, `pnj2k_buffer` | Plain memory: the program's to share. |

## Decoding into a buffer

`pnj2k_decode` parses and decodes in one call. The image's size comes from
`pnj2k_probe`, which reads only the main header, or from
`pnj2k_codestream_image_info` (below):

```c
pnj2k_decoder *dec = pnj2k_decoder_new(NULL);

pnj2k_info info;
memset(&info, 0, sizeof info);
info.struct_size = sizeof info;
if (pnj2k_probe(data, len, &info) != PNJ2K_OK) { /* not decodable */ }

pnj2k_decode_params params;
memset(&params, 0, sizeof params);
params.struct_size = sizeof params;
params.format = PNJ2K_FORMAT_RGBA8;   /* four 8-bit components */

pnj2k_image image;
memset(&image, 0, sizeof image);
image.struct_size = sizeof image;
image.size = (size_t)info.width * info.height * 4;
image.pixels = malloc(image.size);

pnj2k_status s = pnj2k_decode(dec, data, len, &params, &image);
if (s != PNJ2K_OK) {
    fprintf(stderr, "%s\n", pnj2k_decoder_last_error(dec));
}
pnj2k_decoder_free(dec);
```

The decode sets the image's `width`, `height`, `format` and `stride`.
Rows are `stride` bytes apart: 0 on input for rows packed together, or any
larger value. A buffer smaller than the image, or a stride shorter than a
row, gives `PNJ2K_BUFFER_TOO_SMALL`; nothing is written past `size`.

With `pixels` NULL the decoder allocates the pixels instead, from its
allocator, and sets `release`, which `pnj2k_image_free` calls to free them.
The image does not need its decoder to be freed.

### What to decode

`pnj2k_decode_params`, all zero for the defaults:

| Field | Meaning | 0 means |
|---|---|---|
| `parse` | the mode and limits for `pnj2k_decode`'s parse | lenient, default limits |
| `cancel` | a cancellation token | none |
| `reduce` | resolution levels to discard: each side halved that many times, rounding up | full resolution |
| `first_component`, `component_count` | the components to decode, in order | every one |
| `format` | a `pnj2k_pixel_format` | the format the components suggest |
| `flags` | `PNJ2K_FLIP_ROWS` (last row first), `PNJ2K_FIXED_POINT` (16-bit 9/7), `PNJ2K_FLOAT_PLANES` | none |
| `layers` | the most quality layers | all of them |

The formats are grey, grey and alpha, RGB and RGBA, each in 8 or 16 bits a
channel. A format takes as many components as it has channels; with none
named, one to four components give those, 16 bits deep where any component
is deeper than 8. Samples are scaled to the format's depth and clamped.
16-bit samples are in native byte order, the buffer aligned to 2 and the
stride even. Components a colour transform joins to those asked for are
decoded as well, but not output. A JP2 file decoded with no components named
gives its channels: palette indices looked up, channels in the order its
channel definitions give.

## Codestreams: parse once, decode many

`pnj2k_codestream_parse` reads the main header and where each tile-part's
packets lie, and keeps no reference to the data. Each call on the
codestream is handed the data again, the same bytes or a longer prefix of
them, so a buffer that grows as bytes arrive can move between calls:

```c
pnj2k_codestream *cs = NULL;
if (pnj2k_codestream_parse(dec, data, len, NULL, &cs) != PNJ2K_OK) { ... }

pnj2k_info info;              /* struct_size set */
pnj2k_codestream_info(cs, &info);
params.reduce = info.max_reduce < 2 ? info.max_reduce : 2;

pnj2k_image image;            /* struct_size set, pixels NULL */
pnj2k_codestream_image_info(dec, cs, &params, &image);
image.pixels = malloc(image.size);
pnj2k_codestream_decode(dec, cs, data, len, &params, &image);

/* More bytes of the same file arrived. */
pnj2k_codestream_extend(dec, cs, data, longer_len);
pnj2k_codestream_decode(dec, cs, data, longer_len, &params, &image);

pnj2k_codestream_free(cs);
```

- `pnj2k_codestream_info` fills `max_reduce`, the most levels a decode can
  discard, which a probe cannot know.
- `pnj2k_codestream_image_info` fills an image's width, height, format,
  stride and the `size` a decode of the same parameters needs, without
  decoding.
- `pnj2k_codestream_extend` takes a longer prefix of the same file: it
  parses the headers it adds and reads every tile's packets on from where it
  stopped, and decodes given exactly that data use them. A prefix shorter
  than the last, or with another main header, gives `PNJ2K_DATA_MISMATCH`;
  a different file with the same main header is not detected, so a program
  that reuses a buffer for another file parses it afresh.
- `pnj2k_codestream_component` and `pnj2k_codestream_comment` describe the
  components and the comment marker segments.
- The parse's mode and limits hold for its decodes (`params.parse` is
  ignored). Strict mode fails with `PNJ2K_STRICT` where lenient mode would
  warn. The limits refuse images too large for the caller before anything
  is allocated for them; a field of `pnj2k_parse_params` left 0 keeps its
  default.

## Reach

How much of the codestream some data holds: for each number of discarded
levels, the quality layers whose packets are wholly present. A program
fetching a file in pieces asks it to decide whether the bytes it has are
enough:

```c
pnj2k_reach reach;            /* struct_size set */
pnj2k_codestream_reach(dec, cs, data, len, &reach);
if (2 < reach.levels && reach.layers[2] > 0) {
    /* a decode discarding 2 levels has at least a layer */
}
```

`pnj2k_decoder_reach` gives the reach of the decoder's last decode, which
is the same.

## Planes

`pnj2k_decode_planes` and `pnj2k_codestream_decode_planes` decode each
component into a plane of its own, at its own size, precision and
signedness: exact output for any Part 1 image, including those whose
components differ in size or are deeper than 16 bits.

```c
pnj2k_planes *planes = NULL;
pnj2k_codestream_decode_planes(dec, cs, data, len, NULL, &planes);
for (size_t i = 0; i < pnj2k_planes_count(planes); i++) {
    pnj2k_plane p;            /* struct_size set */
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

`pnj2k_decoder_new` takes NULL or an allocator, which provides the memory a
decoder hands to the program: the pixels of images it allocates and the
samples of planes, which it copies there. The decoder's working memory comes
from the system allocator.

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
(`PNJ2K_ALIGNMENT`, 16); a NULL ends the call with `PNJ2K_OUT_OF_MEMORY`.
`deallocate` is given back the size and alignment it was asked for. Both are
called on the decoding thread, must not unwind, and must work for as long as
anything they allocated lives. Memory from the program's own allocator may
be freed by the program instead of `pnj2k_image_free`.

## Warnings

What lenient mode worked around, from the last successful parse, extension
or decode on a decoder:

```c
for (size_t i = 0; i < pnj2k_decoder_warning_count(dec); i++) {
    pnj2k_warning w;          /* struct_size set */
    pnj2k_decoder_warning(dec, i, &w);
    fprintf(stderr, "%s\n", w.message);
}
```

`kind` is a `pnj2k_warning_kind`, with `offset`, `code` and `tile` set where
the kind has them. A file cut short warns `PNJ2K_WARNING_TRUNCATED` and
decodes to what its whole packets give. Messages last until the next call on
the decoder.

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
outlives the decodes given it.

## Encoding

`pnj2k_encode` writes an image of interleaved 8-bit channels (1 to 16) as a
codestream in Second Life's upload profile: one tile, LRCP, 64x64
code-blocks, 5 decomposition levels at every size, and quality layers of
600 and 2000 bytes, then four times larger up to an eighth of the raw
image. The bytes come from the encoder's allocator and carry their release
function, so freeing them needs no encoder:

```c
pnj2k_encoder *enc = pnj2k_encoder_new(NULL);
pnj2k_source src = { sizeof src };
src.pixels = rgba;
src.size = width * height * 4;
src.width = width;
src.height = height;
src.channels = 4;

pnj2k_encode_params params = { sizeof params };
params.comment = "uploaded";
params.flags = PNJ2K_ENCODE_FLIP_ROWS;         /* rows bottom to top */
params.content = PNJ2K_CONTENT_COLOUR;

pnj2k_buffer out = { sizeof out };
if (pnj2k_encode(enc, &src, &params, &out) == PNJ2K_OK) {
    /* out.data, out.len */
    pnj2k_buffer_free(&out);
} else {
    fprintf(stderr, "%s
", pnj2k_encoder_last_error(enc));
}
pnj2k_encoder_free(enc);
```

All zeros but `struct_size` in `pnj2k_encode_params`, or NULL, are the
defaults: lossy colour, the library's error weighting, no comment.

| Field | Does |
|---|---|
| `flags` | `PNJ2K_ENCODE_REVERSIBLE` (lossless: the 5/3 wavelet, the reversible colour transform and an unbounded last layer), `PNJ2K_ENCODE_FLIP_ROWS`, `PNJ2K_ENCODE_PACKET_LENGTHS` (PLT), `PNJ2K_ENCODE_FILL_TRANSPARENT` (fill the colour under alpha 0 from its neighbours), `PNJ2K_ENCODE_NO_QUALITY_CAP` |
| `content` | `PNJ2K_CONTENT_COLOUR`; `PNJ2K_CONTENT_DATA` for packed maps (no colour transform, equal weights); `PNJ2K_CONTENT_NORMAL` for normal maps (renormalised when resized; lossless with whichever colour transform gives less) |
| `weighting` | `PNJ2K_WEIGHTING_DEFAULT`, `_OFF`, `_CHROMA`, or `_DISTANCE` with `pixels_per_degree` |
| `resize_width`, `resize_height` | resize first: colour in linear light, normals renormalised |
| `rate` | the last lossy layer as a fraction of the raw image; 0 for an eighth |
| `quality_cap` | the mean squared error per sample past which no passes are added; 0 for the default |

An RGBA image whose alpha is 255 everywhere is coded as three components;
the layers' sizes stay those of the image handed in.

`pnj2k_resize` resizes as an encode would, into a buffer of the caller's,
for programs that keep the resized image: colour in linear light, normal
maps renormalised, data as it is.

## Statuses

| Status | Meaning |
|---|---|
| `PNJ2K_OK` | success |
| `PNJ2K_NOT_JPEG2000` | neither a codestream nor a JP2 file |
| `PNJ2K_TRUNCATED` | the data ends inside the main header |
| `PNJ2K_INVALID_DATA` | a header holds a value the standard does not allow |
| `PNJ2K_UNSUPPORTED` | outside Part 1, or outside what pnj2k decodes |
| `PNJ2K_LIMIT_EXCEEDED` | the image is larger than the limits allow |
| `PNJ2K_INVALID_REQUEST` | components, levels or a format the codestream cannot give; an image the encoder cannot take |
| `PNJ2K_DATA_MISMATCH` | not the data the codestream was parsed from |
| `PNJ2K_STRICT` | strict mode met something lenient mode works around |
| `PNJ2K_CANCELLED` | the token was raised |
| `PNJ2K_INVALID_ARGUMENT` | a NULL pointer, a wrong `struct_size`, an unknown value |
| `PNJ2K_BUFFER_TOO_SMALL` | the buffer or its stride is too small |
| `PNJ2K_OUT_OF_MEMORY` | the program's allocator returned NULL |
| `PNJ2K_INTERNAL` | a bug in pnj2k, caught |

[cargo-c]: https://github.com/lu-zero/cargo-c
