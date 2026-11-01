/* SPDX-License-Identifier: MIT OR Apache-2.0 */

/*
 * Calls every function in pnj2k.h, as a C program linked to the library
 * does: decodes the documentation's sample, an 8x8 greyscale codestream
 * whose packets are empty, so that it decodes to mid-grey, and encodes an
 * image and decodes it back.
 *
 * `cargo xtask c-test` builds it against the static library and runs it
 * with the sample's path. It exits 0 when every check passes.
 */

#include <pnj2k.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;

#define CHECK(cond)                                                       \
    do {                                                                  \
        if (!(cond)) {                                                    \
            fprintf(stderr, "%s:%d: check failed: %s\n", __FILE__,       \
                    __LINE__, #cond);                                     \
            failures++;                                                   \
        }                                                                 \
    } while (0)

#define CHECK_STATUS(dec, call, want)                                     \
    do {                                                                  \
        pnj2k_status got_ = (call);                                       \
        if (got_ != (want)) {                                             \
            fprintf(stderr, "%s:%d: %s gave %d (%s: %s), not %d\n",       \
                    __FILE__, __LINE__, #call, (int)got_,                 \
                    pnj2k_status_message((uint32_t)got_),                 \
                    pnj2k_decoder_last_error(dec), (int)(want));          \
            failures++;                                                   \
        }                                                                 \
    } while (0)

/* An allocator that counts what it gives and takes back. */
struct counts {
    size_t allocs, frees, live;
};

static void *count_alloc(void *user, size_t size, size_t align) {
    struct counts *c = (struct counts *)user;
    void *p;
    if (align > 16) {
        return NULL;
    }
    /* malloc's alignment is 16 on every platform CI runs on. */
    p = malloc(size);
    if (p) {
        c->allocs++;
        c->live += size;
    }
    return p;
}

static void count_free(void *user, void *ptr, size_t size, size_t align) {
    struct counts *c = (struct counts *)user;
    (void)align;
    c->frees++;
    c->live -= size;
    free(ptr);
}

static unsigned char *read_file(const char *path, size_t *len) {
    FILE *f = fopen(path, "rb");
    unsigned char *data;
    long n;
    if (!f) {
        return NULL;
    }
    if (fseek(f, 0, SEEK_END) != 0 || (n = ftell(f)) < 0 || fseek(f, 0, SEEK_SET) != 0) {
        fclose(f);
        return NULL;
    }
    data = (unsigned char *)malloc((size_t)n + 1);
    if (data && fread(data, 1, (size_t)n, f) != (size_t)n) {
        free(data);
        data = NULL;
    }
    fclose(f);
    *len = (size_t)n;
    return data;
}

static int all_equal(const unsigned char *p, size_t n, unsigned char v) {
    size_t i;
    for (i = 0; i < n; i++) {
        if (p[i] != v) {
            return 0;
        }
    }
    return 1;
}

static void test_version(void) {
    CHECK(pnj2k_abi_version() == PNJ2K_ABI_VERSION);
    CHECK(strlen(pnj2k_version()) >= 5);
    CHECK(strcmp(pnj2k_status_message(PNJ2K_OK), "success") == 0);
    CHECK(strcmp(pnj2k_status_message(1000), "unknown status") == 0);
}

static void test_probe(const unsigned char *data, size_t len) {
    pnj2k_info info;
    memset(&info, 0, sizeof info);
    info.struct_size = sizeof info;
    CHECK_STATUS(NULL, pnj2k_probe(data, len, &info), PNJ2K_OK);
    CHECK(info.width == 8 && info.height == 8 && info.components == 1);
    CHECK(info.precision == 8 && info.levels == 1 && info.layers == 1);
    CHECK(info.progression == PNJ2K_PROGRESSION_LRCP && info.reversible);
    CHECK_STATUS(NULL, pnj2k_probe(data, 3, &info), PNJ2K_TRUNCATED);
    CHECK_STATUS(NULL, pnj2k_probe(NULL, 5, &info), PNJ2K_INVALID_ARGUMENT);
    info.struct_size = 4;
    CHECK_STATUS(NULL, pnj2k_probe(data, len, &info), PNJ2K_INVALID_ARGUMENT);
}

static void test_decode(const unsigned char *data, size_t len) {
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    unsigned char pixels[8 * 8];
    unsigned char rgba[8 * 8 * 4];
    pnj2k_image image;
    pnj2k_decode_params params;
    pnj2k_reach reach;

    CHECK(dec != NULL);

    /* Into the caller's buffer, with every default. */
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    image.pixels = pixels;
    image.size = sizeof pixels;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, NULL, &image), PNJ2K_OK);
    CHECK(image.width == 8 && image.height == 8 && image.stride == 8);
    CHECK(image.format == PNJ2K_FORMAT_GRAY8 && image.release == NULL);
    CHECK(all_equal(pixels, sizeof pixels, 128));
    CHECK(strcmp(pnj2k_decoder_last_error(dec), "") == 0);
    CHECK(pnj2k_decoder_warning_count(dec) == 0);

    memset(&reach, 0, sizeof reach);
    reach.struct_size = sizeof reach;
    CHECK_STATUS(dec, pnj2k_decoder_reach(dec, &reach), PNJ2K_OK);
    CHECK(reach.complete && reach.levels == 2 && reach.layers[0] == 1);

    /* Discard a level, flip the rows, ask for a format. */
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.reduce = 1;
    params.flags = PNJ2K_FLIP_ROWS;
    params.format = PNJ2K_FORMAT_GRAY8;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
    CHECK(image.width == 4 && image.height == 4 && image.stride == 4);

    /* A format whose channels differ from the components. */
    params.format = PNJ2K_FORMAT_RGBA8;
    image.pixels = rgba;
    image.size = sizeof rgba;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image),
                 PNJ2K_INVALID_REQUEST);
    CHECK(strlen(pnj2k_decoder_last_error(dec)) > 0);

    /* A buffer too small. */
    params.format = PNJ2K_FORMAT_AUTO;
    params.reduce = 0;
    image.pixels = pixels;
    image.size = sizeof pixels - 1;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image),
                 PNJ2K_BUFFER_TOO_SMALL);

    /* Pixels the decoder allocates, freed with the image. */
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, NULL, &image), PNJ2K_OK);
    CHECK(image.pixels != NULL && image.release != NULL && image.size == 64);
    CHECK(image.pixels && all_equal(image.pixels, 64, 128));
    pnj2k_image_free(&image);
    CHECK(image.pixels == NULL);

    /* A truncated prefix decodes, with a warning. */
    image.pixels = pixels;
    image.size = sizeof pixels;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len - 2, NULL, &image), PNJ2K_OK);
    CHECK(pnj2k_decoder_warning_count(dec) == 1);
    {
        pnj2k_warning w;
        memset(&w, 0, sizeof w);
        w.struct_size = sizeof w;
        CHECK_STATUS(dec, pnj2k_decoder_warning(dec, 0, &w), PNJ2K_OK);
        CHECK(w.kind == PNJ2K_WARNING_TRUNCATED && w.message && strlen(w.message) > 0);
    }

    pnj2k_decoder_free(dec);
}

static void test_codestream(const unsigned char *data, size_t len) {
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    pnj2k_codestream *cs = NULL;
    pnj2k_parse_params parse;
    pnj2k_info info;
    pnj2k_component comp;
    pnj2k_reach reach;
    pnj2k_image image;
    unsigned char pixels[64];

    memset(&parse, 0, sizeof parse);
    parse.struct_size = sizeof parse;
    parse.mode = PNJ2K_MODE_LENIENT;

    /* Parse a prefix, then extend it to the whole file. */
    CHECK_STATUS(dec, pnj2k_codestream_parse(dec, data, len - 6, &parse, &cs), PNJ2K_OK);
    CHECK(cs != NULL);
    memset(&reach, 0, sizeof reach);
    reach.struct_size = sizeof reach;
    CHECK_STATUS(dec, pnj2k_codestream_reach(dec, cs, data, len - 6, &reach), PNJ2K_OK);
    CHECK(!reach.complete);
    CHECK_STATUS(dec, pnj2k_codestream_extend(dec, cs, data, len), PNJ2K_OK);
    CHECK_STATUS(dec, pnj2k_codestream_reach(dec, cs, data, len, &reach), PNJ2K_OK);
    CHECK(reach.complete);

    memset(&info, 0, sizeof info);
    info.struct_size = sizeof info;
    CHECK_STATUS(dec, pnj2k_codestream_info(cs, &info), PNJ2K_OK);
    CHECK(info.components == 1 && info.max_reduce == 1);

    memset(&comp, 0, sizeof comp);
    comp.struct_size = sizeof comp;
    CHECK_STATUS(dec, pnj2k_codestream_component(cs, 0, &comp), PNJ2K_OK);
    CHECK(comp.precision == 8 && comp.dx == 1 && comp.dy == 1 && !comp.is_signed);
    CHECK_STATUS(dec, pnj2k_codestream_component(cs, 1, &comp), PNJ2K_INVALID_ARGUMENT);

    /* The sample has no comments. */
    CHECK(pnj2k_codestream_comment_count(cs) == 0);
    {
        pnj2k_comment com;
        memset(&com, 0, sizeof com);
        com.struct_size = sizeof com;
        CHECK_STATUS(dec, pnj2k_codestream_comment(cs, 0, &com), PNJ2K_INVALID_ARGUMENT);
    }

    /* The buffer a decode needs, then the decode into it. */
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    CHECK_STATUS(dec, pnj2k_codestream_image_info(dec, cs, NULL, &image), PNJ2K_OK);
    CHECK(image.width == 8 && image.height == 8 && image.size == 64);
    image.pixels = pixels;
    CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, len, NULL, &image), PNJ2K_OK);
    CHECK(all_equal(pixels, sizeof pixels, 128));

    /* Data that is not what the codestream was parsed from. */
    CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, 8, NULL, &image),
                 PNJ2K_DATA_MISMATCH);

    pnj2k_codestream_free(cs);
    pnj2k_decoder_free(dec);
}

static void test_planes(const unsigned char *data, size_t len) {
    struct counts counts = {0, 0, 0};
    pnj2k_allocator alloc;
    pnj2k_decoder *dec;
    pnj2k_codestream *cs = NULL;
    pnj2k_planes *planes = NULL;
    pnj2k_plane plane;
    const int32_t *samples;
    size_t i;

    memset(&alloc, 0, sizeof alloc);
    alloc.struct_size = sizeof alloc;
    alloc.allocate = count_alloc;
    alloc.deallocate = count_free;
    alloc.user = &counts;
    dec = pnj2k_decoder_new(&alloc);
    CHECK(dec != NULL);

    CHECK_STATUS(dec, pnj2k_decode_planes(dec, data, len, NULL, &planes), PNJ2K_OK);
    CHECK(pnj2k_planes_count(planes) == 1);
    memset(&plane, 0, sizeof plane);
    plane.struct_size = sizeof plane;
    CHECK_STATUS(dec, pnj2k_planes_get(planes, 0, &plane), PNJ2K_OK);
    CHECK(plane.width == 8 && plane.height == 8 && plane.precision == 8);
    CHECK(plane.sample_type == PNJ2K_SAMPLES_I32 && plane.stride == 32);
    samples = (const int32_t *)plane.samples;
    for (i = 0; samples && i < 64; i++) {
        CHECK(samples[i] == 128);
    }
    CHECK_STATUS(dec, pnj2k_planes_get(planes, 1, &plane), PNJ2K_INVALID_ARGUMENT);
    CHECK(counts.allocs == 1 && counts.live == 64 * 4);
    pnj2k_planes_free(planes);
    CHECK(counts.frees == 1 && counts.live == 0);

    CHECK_STATUS(dec, pnj2k_codestream_parse(dec, data, len, NULL, &cs), PNJ2K_OK);
    CHECK_STATUS(dec, pnj2k_codestream_decode_planes(dec, cs, data, len, NULL, &planes),
                 PNJ2K_OK);
    CHECK(pnj2k_planes_count(planes) == 1);
    pnj2k_planes_free(planes);
    pnj2k_codestream_free(cs);
    pnj2k_decoder_free(dec);
    CHECK(counts.allocs == counts.frees && counts.live == 0);
}

static void test_cancel(const unsigned char *data, size_t len) {
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    pnj2k_cancel *token = pnj2k_cancel_new();
    pnj2k_decode_params params;
    pnj2k_image image;
    unsigned char pixels[64];

    CHECK(token != NULL && !pnj2k_cancel_is_raised(token));
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.cancel = token;
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    image.pixels = pixels;
    image.size = sizeof pixels;

    pnj2k_cancel_raise(token);
    CHECK(pnj2k_cancel_is_raised(token));
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_CANCELLED);
    pnj2k_cancel_reset(token);
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);

    pnj2k_cancel_free(token);
    pnj2k_decoder_free(dec);
}

/* Encodes a gradient losslessly through a counting allocator, decodes it
 * back exactly, and refuses bad arguments. */
static void test_encode(void) {
    enum { W = 24, H = 16 };
    unsigned char rgb[W * H * 3];
    unsigned char back[W * H * 3];
    struct counts counts = { 0, 0, 0 };
    pnj2k_allocator alloc;
    pnj2k_encoder *enc;
    pnj2k_decoder *dec;
    pnj2k_source src;
    pnj2k_encode_params params;
    pnj2k_buffer out;
    pnj2k_image image;
    int x, y;

    for (y = 0; y < H; ++y) {
        for (x = 0; x < W; ++x) {
            unsigned char *p = rgb + (y * W + x) * 3;
            p[0] = (unsigned char)(x * 10);
            p[1] = (unsigned char)(y * 15);
            p[2] = (unsigned char)(x + y);
        }
    }
    memset(&alloc, 0, sizeof alloc);
    alloc.struct_size = sizeof alloc;
    alloc.allocate = count_alloc;
    alloc.deallocate = count_free;
    alloc.user = &counts;
    enc = pnj2k_encoder_new(&alloc);
    dec = pnj2k_decoder_new(NULL);
    CHECK(enc != NULL && dec != NULL);

    memset(&src, 0, sizeof src);
    src.struct_size = sizeof src;
    src.pixels = rgb;
    src.size = sizeof rgb;
    src.width = W;
    src.height = H;
    src.channels = 3;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.flags = PNJ2K_ENCODE_REVERSIBLE;
    params.content = PNJ2K_CONTENT_COLOUR;
    params.weighting = PNJ2K_WEIGHTING_DEFAULT;
    params.comment = "from C";
    memset(&out, 0, sizeof out);
    out.struct_size = sizeof out;

    if (pnj2k_encode(enc, &src, &params, &out) != PNJ2K_OK) {
        fprintf(stderr, "pnj2k_encode: %s\n", pnj2k_encoder_last_error(enc));
        failures++;
    } else {
        CHECK(out.data != NULL && out.len > 0 && counts.allocs == 1);
        CHECK(pnj2k_encoder_last_error(enc)[0] == '\0');
        memset(&image, 0, sizeof image);
        image.struct_size = sizeof image;
        image.pixels = back;
        image.size = sizeof back;
        CHECK_STATUS(dec, pnj2k_decode(dec, out.data, out.len, NULL, &image), PNJ2K_OK);
        CHECK(image.width == W && image.height == H);
        CHECK(memcmp(back, rgb, sizeof rgb) == 0);
    }
    pnj2k_buffer_free(&out);
    CHECK(out.data == NULL && counts.frees == 1 && counts.live == 0);
    pnj2k_buffer_free(NULL);

    /* No pixels, an unknown flag, no encoder. */
    src.pixels = NULL;
    CHECK(pnj2k_encode(enc, &src, NULL, &out) == PNJ2K_INVALID_ARGUMENT);
    CHECK(pnj2k_encoder_last_error(enc)[0] != '\0');
    src.pixels = rgb;
    params.flags = 1u << 30;
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_ARGUMENT);
    CHECK(pnj2k_encode(NULL, &src, NULL, &out) == PNJ2K_INVALID_ARGUMENT);
    CHECK(strcmp(pnj2k_encoder_last_error(NULL), "the encoder is NULL") == 0);
    CHECK(strcmp(pnj2k_decoder_last_error(NULL), "the decoder is NULL") == 0);

    /* Half the size, in linear light. */
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    image.pixels = back;
    image.size = sizeof back;
    CHECK(pnj2k_resize(enc, &src, W / 2, H / 2, PNJ2K_CONTENT_COLOUR, &image) == PNJ2K_OK);
    CHECK(image.width == W / 2 && image.height == H / 2 && image.format == PNJ2K_FORMAT_RGB8);

    pnj2k_encoder_free(enc);
    pnj2k_encoder_free(NULL);
    pnj2k_decoder_free(dec);
}

int main(int argc, char **argv) {
    size_t len = 0;
    unsigned char *data;

    if (argc != 2) {
        fprintf(stderr, "usage: %s <the documentation's sample codestream>\n", argv[0]);
        return 2;
    }
    data = read_file(argv[1], &len);
    if (!data || len < 16) {
        fprintf(stderr, "cannot read %s\n", argv[1]);
        return 2;
    }

    test_version();
    test_probe(data, len);
    test_decode(data, len);
    test_codestream(data, len);
    test_planes(data, len);
    test_cancel(data, len);
    test_encode();

    free(data);
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    printf("pnj2k %s: every C API check passed\n", pnj2k_version());
    return 0;
}
