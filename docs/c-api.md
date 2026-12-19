# The C API

This is the guide to pnj2k's C library, for C and C++ programmers. It
takes you from building the library to decoding your first image, then
shows how to do the other common tasks.

For every struct, flag and status, see the
[C API reference](c-api-reference.md). The header, `pnj2k.h`, documents
each declaration too.

New to JPEG 2000? [JPEG 2000 in five minutes](../README.md#jpeg-2000-in-five-minutes)
explains the ideas, and the [glossary](glossary.md) has every term.

**Getting started**

- [Building and linking](#building-and-linking)
- [Your first decode](#your-first-decode)
- [Four rules to know](#four-rules-to-know)

**Common tasks**

- [Decode into your own buffer](#decode-into-your-own-buffer)
- [Decode a thumbnail](#decode-a-thumbnail)
- [Show an image while it downloads](#show-an-image-while-it-downloads)
- [Get each component as it is](#get-each-component-as-it-is)
- [Decode files you do not trust](#decode-files-you-do-not-trust)
- [Encode an image](#encode-an-image)
- [Convert a file to HTJ2K](#convert-a-file-to-htj2k)
- [Use threads](#use-threads)

**When something goes wrong**

- [Errors](#errors)
- [Warnings](#warnings)

## Building and linking

You need a Rust toolchain ([rustup.rs](https://rustup.rs)). The easiest
way to get an ordinary C library is [cargo-c], which installs it as
`pnj2k`, with its header and a pkg-config file:

```sh
cargo install cargo-c
cargo cinstall --package pnj2k-capi --release --prefix /usr/local
cc app.c $(pkg-config --cflags --libs --static pnj2k)
```

Or build the libraries alone, and add them to your own build:

```sh
cargo build --package pnj2k-capi --release
```

This writes both libraries to `target/release`. The static one is
`pnj2k_capi.lib` on Windows, and `libpnj2k_capi.a` elsewhere. The header
is `crates/pnj2k-capi/include/pnj2k.h`.

If you link the static library, you must also link the system libraries
that Rust's standard library uses. The pkg-config file lists them for
you. If you do not use it, ask rustc for them:

```sh
rustc --crate-type=staticlib --print=native-static-libs --crate-name=empty - < /dev/null
```

On Windows, write `< NUL` in place of `< /dev/null`.

The library builds for 64-bit, little-endian targets. The reference covers
[smaller and faster builds](c-api-reference.md#building-for-speed).

## Your first decode

This decodes an image to pixels that the library allocates, and prints its
size:

```c
#include <pnj2k.h>
#include <stdio.h>
#include <string.h>

int show_size(const uint8_t *data, size_t len) {
    if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
        return -1; /* the library and the header do not match */
    }

    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    if (!dec) {
        return -1;
    }

    pnj2k_image image;
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;

    int result = -1;
    if (pnj2k_decode(dec, data, len, NULL, &image) == PNJ2K_OK) {
        printf("%ux%u, %zu bytes of pixels\n", image.width, image.height, image.size);
        pnj2k_image_free(&image);
        result = 0;
    } else {
        fprintf(stderr, "pnj2k: %s\n", pnj2k_decoder_last_error(dec));
    }
    pnj2k_decoder_free(dec);
    return result;
}
```

`data` is a whole file that you have read into memory: a codestream or a
JP2 file. The rows of `image.pixels` run from top to bottom, `image.stride`
bytes apart.

`image.format` says what the pixels are: grey, grey and alpha, RGB or RGBA,
with 8 bits a channel, or 16 where the file is deeper. To choose one
yourself, set `format` in the decode parameters.

## Four rules to know

**1. Zero every struct, then set `struct_size`.** Zero is the default for
every field, so you only set what you need:

```c
pnj2k_decode_params params;
memset(&params, 0, sizeof params);
params.struct_size = sizeof params;
params.reduce = 1;
```

The size lets a program and a library of different versions work together.

**2. Check the ABI once, at the start.** Compare `pnj2k_abi_version()` with
`PNJ2K_ABI_VERSION`, as above. If they differ, the library is not the one
your header describes, and you should not call it.

**3. Check every status.** A function that can fail returns `PNJ2K_OK` or a
reason. For a message you can log, call `pnj2k_decoder_last_error`, or the
one for your encoder or transcoder.

**4. Use one decoder for each thread, and keep it.** A decoder reuses its
memory from one image to the next. The same goes for encoders and
transcoders.

You do not need to keep your data for the library's sake. It holds on to
none of your pointers after a call returns.

## Decode into your own buffer

Parse the file into a *codestream*, ask how large the image will be, then
decode into memory of your own:

```c
/* Decodes `data` into memory from malloc. Returns it, or NULL. */
uint8_t *decode_to_malloc(pnj2k_decoder *dec, const uint8_t *data, size_t len,
                          uint32_t *width, uint32_t *height) {
    pnj2k_codestream *cs = NULL;
    if (pnj2k_codestream_parse(dec, data, len, NULL, &cs) != PNJ2K_OK) {
        return NULL;
    }

    pnj2k_decode_params params;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;

    pnj2k_image image;
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;

    /* Fills in the width, height, format, stride and size. */
    if (pnj2k_codestream_image_info(dec, cs, &params, &image) == PNJ2K_OK &&
        (image.pixels = (uint8_t *)malloc(image.size)) != NULL &&
        pnj2k_codestream_decode(dec, cs, data, len, &params, &image) != PNJ2K_OK) {
        free(image.pixels);
        image.pixels = NULL;
    }
    pnj2k_codestream_free(cs);

    *width = image.width;
    *height = image.height;
    return image.pixels;
}
```

You can decode one codestream as often as you like, at different sizes.
You pass `data` each time, because the codestream does not keep a copy.

- **To add padding between rows,** set `image.stride` before you ask for the
  size.
- **To get the bottom row first,** set `PNJ2K_FLIP_ROWS` in `params.flags`.

If you use a struct again for a different size, zero its `stride` first. The
last decode left its own there, and the next one will ask for it.

## Decode a thumbnail

A JPEG 2000 image holds smaller versions of itself. `reduce` halves the
width and the height that many times, and skips the work for the detail you
leave out:

```c
pnj2k_info info;
memset(&info, 0, sizeof info);
info.struct_size = sizeof info;
pnj2k_codestream_info(cs, &info);

/* An eighth of the width and height, or as near as the file allows. */
params.reduce = info.max_reduce < 3 ? info.max_reduce : 3;
```

To decode one rectangle instead, set `region_x`, `region_y`, `region_width`
and `region_height`. They are in pixels of the image as decoded, so after
any `reduce`.

## Show an image while it downloads

A file decodes as soon as its main header has arrived. Parse what you have,
then *extend* the codestream as more comes in:

```c
/* The first bytes have arrived. */
pnj2k_status status = pnj2k_codestream_parse(dec, data, arrived, NULL, &cs);
if (status == PNJ2K_TRUNCATED) {
    /* Too early: wait for more, and try again. */
}
pnj2k_codestream_decode(dec, cs, data, arrived, &params, &image);

/* More has. Pass the file from its start, not only the new bytes. */
pnj2k_codestream_extend(dec, cs, data, arrived_now);
pnj2k_codestream_decode(dec, cs, data, arrived_now, &params, &image);
```

To find out whether a decode is worth it yet, ask for the *reach*: how many
quality layers have arrived for each resolution.

```c
pnj2k_reach reach;
memset(&reach, 0, sizeof reach);
reach.struct_size = sizeof reach;
pnj2k_codestream_reach(dec, cs, data, arrived, &reach);
if (2 < reach.levels && reach.layers[2] > 0) {
    /* A decode with reduce = 2 has at least one layer to show. */
}
```

If you decode many files one after another, `pnj2k_codestream_parse_again`
reuses a codestream for the next one.

## Get each component as it is

Some images do not fit a pixel format: their components differ in size, or
are signed, or have more than 16 bits. *Planes* give you each component's
samples untouched:

```c
pnj2k_planes *planes = NULL;
if (pnj2k_codestream_decode_planes(dec, cs, data, len, NULL, &planes) == PNJ2K_OK) {
    for (size_t i = 0; i < pnj2k_planes_count(planes); i++) {
        pnj2k_plane plane;
        memset(&plane, 0, sizeof plane);
        plane.struct_size = sizeof plane;
        pnj2k_planes_get(planes, i, &plane);
        /* plane.samples: plane.height rows of plane.width samples,
           plane.stride bytes apart, each a plane.sample_type */
    }
    pnj2k_planes_free(planes);
}
```

Samples are `int32_t`, or `int64_t` for components deeper than 31 bits. If
the components differ only in size, the `PNJ2K_UPSAMPLE` flag gives you
ordinary pixels instead. To convert a JP2 file's colours, use
`PNJ2K_SRGB`.

## Decode files you do not trust

No input should make the library crash. But a tiny file can still claim to
be an enormous image, so set limits that suit your program. They go in the
parse parameters:

```c
pnj2k_parse_params limits;
memset(&limits, 0, sizeof limits);
limits.struct_size = sizeof limits;
limits.max_width = 4096;
limits.max_height = 4096;
limits.max_components = 5;

pnj2k_status status = pnj2k_codestream_parse(dec, data, len, &limits, &cs);
if (status == PNJ2K_LIMIT_EXCEEDED) {
    /* larger than you allow */
}
```

A small hostile file can also take a long time to decode. To bound that, set
`max_area`, or create a *cancellation token* that another thread can raise:

```c
pnj2k_cancel *token = pnj2k_cancel_new();
params.cancel = token;
/* on another thread: */ pnj2k_cancel_raise(token);
/* the decode returns PNJ2K_CANCELLED */
```

Free the token with `pnj2k_cancel_free` once no decode is using it.

## Encode an image

This encodes RGB pixels losslessly:

```c
int encode_rgb(const uint8_t *rgb, uint32_t width, uint32_t height, FILE *file) {
    pnj2k_encoder *enc = pnj2k_encoder_new(NULL);
    if (!enc) {
        return -1;
    }

    pnj2k_source source;
    memset(&source, 0, sizeof source);
    source.struct_size = sizeof source;
    source.pixels = rgb;
    source.size = (size_t)width * height * 3;
    source.width = width;
    source.height = height;
    source.channels = 3;

    pnj2k_encode_params params;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.flags = PNJ2K_ENCODE_REVERSIBLE; /* lossless */

    pnj2k_buffer out;
    memset(&out, 0, sizeof out);
    out.struct_size = sizeof out;

    int result = -1;
    if (pnj2k_encode(enc, &source, &params, &out) == PNJ2K_OK) {
        result = fwrite(out.data, 1, out.len, file) == out.len ? 0 : -1;
        pnj2k_buffer_free(&out);
    } else {
        fprintf(stderr, "pnj2k: %s\n", pnj2k_encoder_last_error(enc));
    }
    pnj2k_encoder_free(enc);
    return result;
}
```

**To choose a size or a quality,** describe the quality layers. Each says
where one layer ends. This asks for a preview of 2000 bytes, then a PSNR of
40 dB:

```c
pnj2k_layer layers[2];
memset(layers, 0, sizeof layers);
layers[0].struct_size = layers[1].struct_size = sizeof layers[0];
layers[0].kind = PNJ2K_LAYER_BYTES;
layers[0].value = 2000;
layers[1].kind = PNJ2K_LAYER_PSNR;
layers[1].value = 40;

pnj2k_codestream_params coding;
memset(&coding, 0, sizeof coding);
coding.struct_size = sizeof coding;
coding.fields = PNJ2K_CS_LAYERS; /* which members below are set */
coding.layers = layers;
coding.layer_count = 2;

params.flags = 0; /* lossy */
params.codestream = &coding;
```

**For textures that a viewer streams,** there is a ready-made preset, the
upload profile of Second Life and OpenSim viewers:

```c
params.preset = PNJ2K_PRESET_SECOND_LIFE;
params.content = PNJ2K_CONTENT_COLOUR; /* or _DATA, or _NORMAL */
```

**For a JP2 file** rather than a raw codestream, point `params.jp2` at a
`pnj2k_jp2_params`. Zeroed, it describes ordinary sRGB or greyscale images.

The reference lists [every encoder option](c-api-reference.md#encoding),
including tiles, HTJ2K, 16-bit samples and separate planes.

## Convert a file to HTJ2K

HTJ2K files are slightly larger, and several times as fast to decode. A
*transcode* converts a file without decoding it to pixels, so it is fast,
and the samples stay the same:

```c
pnj2k_transcoder *tr = pnj2k_transcoder_new(NULL);

pnj2k_buffer out;
memset(&out, 0, sizeof out);
out.struct_size = sizeof out;

/* `cs` is a codestream that you parsed from `data`. */
if (pnj2k_transcode(tr, cs, data, len, NULL, &out, NULL) == PNJ2K_OK) {
    /* out.data holds out.len bytes of HTJ2K */
    pnj2k_buffer_free(&out);
} else {
    fprintf(stderr, "pnj2k: %s\n", pnj2k_transcoder_last_error(tr));
}
pnj2k_transcoder_free(tr);
```

A JP2 file becomes a JPH file. By default, the output has one quality layer.
The [transcode parameters](c-api-reference.md#transcode-parameters) can keep
the input's.

## Use threads

**Many images?** Give each thread a decoder of its own. This is the fastest
way through a lot of work. Threads can share one parsed codestream.

**One large image?** Set `params.threads` to spread a single decode over
that many:

```c
params.threads = 8;
```

**Both?** Make a pool and share it. However many decoders use it, they run
no more threads between them than it has:

```c
pnj2k_pool *pool = pnj2k_pool_new(0); /* as many threads as the machine runs */
params.pool = pool;
```

Free it with `pnj2k_pool_free` once nothing is using it. Build the library
with `--features parallel` so that the pool keeps its threads, rather than
starting them for each decode.

Encoders and transcoders take the same `threads` and `pool` fields. The
result is the same on any number of threads, and the library starts none that
you did not ask for. The reference explains
[how to size a pool](c-api-reference.md#sharing-threads-between-decoders).

## Errors

These are the statuses worth handling on their own:

| Status | What to do |
|---|---|
| `PNJ2K_TRUNCATED` | The main header has not arrived yet. Wait for more data. |
| `PNJ2K_NOT_JPEG2000` | It is another kind of file. |
| `PNJ2K_UNSUPPORTED` | The file needs something pnj2k does not do. The message says what. |
| `PNJ2K_LIMIT_EXCEEDED` | The image is larger than [your limits](#decode-files-you-do-not-trust). |
| `PNJ2K_BUFFER_TOO_SMALL` | Your buffer, or its stride, is too small for the image. |
| `PNJ2K_INVALID_ARGUMENT` | Usually a struct that was not zeroed, or has no `struct_size`. |
| `PNJ2K_INVALID_REQUEST` | The request does not suit this image, such as more levels than it has. |

After a failure, `pnj2k_decoder_last_error` gives a message about that call.
It lasts until the next call on the decoder. `pnj2k_status_message` describes
any status in general. The reference has [every status](c-api-reference.md#statuses).

## Warnings

By default the library is *lenient*: it decodes what it can of a damaged or
incomplete file, and tells you what was wrong. After a decode that worked,
you can log the warnings:

```c
for (size_t i = 0; i < pnj2k_decoder_warning_count(dec); i++) {
    pnj2k_warning warning;
    memset(&warning, 0, sizeof warning);
    warning.struct_size = sizeof warning;
    pnj2k_decoder_warning(dec, i, &warning);
    fprintf(stderr, "warning: %s\n", warning.message);
}
```

A file that was cut short gives `PNJ2K_WARNING_TRUNCATED`.

To refuse such files instead, set `mode` to `PNJ2K_MODE_STRICT` in the parse
parameters. Use that to check files, not to show them to people.
[behaviour.md](behaviour.md) describes both modes in full.

## Where to go next

- [C API reference](c-api-reference.md): every struct, flag and status, who
  owns what, custom allocators, and what changed in each ABI version.
- [What pnj2k supports](support.md), and its limits.
- [`ctest/pnj2k_test.c`](../crates/pnj2k-capi/ctest/pnj2k_test.c): a program
  that calls every function in the header.

[cargo-c]: https://github.com/lu-zero/cargo-c
