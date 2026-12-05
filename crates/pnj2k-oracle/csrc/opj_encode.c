/*
 * OpenJPEG's encoder with the parameters an OpenJPEG-based Second Life
 * viewer uploads with, for pnj2k-oracle's quality comparisons: one tile,
 * LRCP, rate allocation by distortion with layers at byte targets, the
 * irreversible colour transform on three or more components, and fewer
 * levels for images too small for OpenJPEG to take five.
 */

#include <stdlib.h>
#include <string.h>

#include "openjpeg.h"

struct sink {
    unsigned char *data;
    size_t pos;
    size_t len;
    size_t cap;
};

static int sink_reserve(struct sink *s, size_t end)
{
    if (end > s->cap) {
        size_t cap = s->cap ? s->cap * 2 : 65536;
        while (cap < end) {
            cap *= 2;
        }
        unsigned char *grown = (unsigned char *)realloc(s->data, cap);
        if (!grown) {
            return 0;
        }
        memset(grown + s->cap, 0, cap - s->cap);
        s->data = grown;
        s->cap = cap;
    }
    return 1;
}

static OPJ_SIZE_T sink_write(void *buf, OPJ_SIZE_T n, void *user)
{
    struct sink *s = (struct sink *)user;
    if (!sink_reserve(s, s->pos + n)) {
        return (OPJ_SIZE_T)-1;
    }
    memcpy(s->data + s->pos, buf, n);
    s->pos += n;
    if (s->pos > s->len) {
        s->len = s->pos;
    }
    return n;
}

static OPJ_OFF_T sink_skip(OPJ_OFF_T n, void *user)
{
    struct sink *s = (struct sink *)user;
    if (n < 0 || !sink_reserve(s, s->pos + (size_t)n)) {
        return -1;
    }
    s->pos += (size_t)n;
    if (s->pos > s->len) {
        s->len = s->pos;
    }
    return n;
}

static OPJ_BOOL sink_seek(OPJ_OFF_T n, void *user)
{
    struct sink *s = (struct sink *)user;
    if (n < 0 || !sink_reserve(s, (size_t)n)) {
        return OPJ_FALSE;
    }
    s->pos = (size_t)n;
    return OPJ_TRUE;
}

static void quiet(const char *msg, void *user)
{
    (void)msg;
    (void)user;
}

/*
 * Encodes `comps` interleaved 8-bit channels of a `w` by `h` image, rows top
 * to bottom, with layers ending at `layer_bytes` (0 for an unbounded last
 * layer). `weighted` sets the component weights 1, 0.3, 0.3, 1 through the
 * viewer's patched OpenJPEG. Returns 0 and the codestream in `out`, to be
 * released with pnj2k_oracle_opj_free, 2 when lossy colour weighting needs
 * an unpatched library's missing hook, or 1 for an encode failure.
 */
int pnj2k_oracle_opj_encode(const unsigned char *px, int w, int h, int comps, int reversible,
                            const unsigned int *layer_bytes, int layers, int weighted,
                            unsigned char **out, size_t *out_len)
{
    opj_cparameters_t params;
    opj_image_cmptparm_t cmpt[16];
    opj_image_t *image;
    opj_codec_t *codec;
    opj_stream_t *stream;
    struct sink sink = { NULL, 0, 0, 0 };
    int c, i, ok = 0;
    double raw = (double)w * (double)h * (double)comps;

    if (comps < 1 || comps > 16 || layers < 1 || layers > 100) {
        return 1;
    }
#ifndef PNJ2K_OPJ_COMPONENT_WEIGHTS
    if (weighted && !reversible && comps >= 3) {
        return 2;
    }
#endif
    opj_set_default_encoder_parameters(&params);
    params.cod_format = 0;
    params.prog_order = OPJ_LRCP;
    params.cp_disto_alloc = 1;
    params.irreversible = reversible ? 0 : 1;
    params.tcp_numlayers = layers;
    for (i = 0; i < layers; ++i) {
        params.tcp_rates[i] = (layer_bytes[i] == 0 || layer_bytes[i] >= raw)
                                  ? 0.0f
                                  : (float)(raw / (double)layer_bytes[i]);
    }
    params.cp_comment = (char *)"pnj2k-oracle";
    params.tcp_mct = comps >= 3 ? 1 : 0;
    {
        /* OpenJPEG refuses more resolutions than the smaller side allows. */
        int side = w < h ? w : h;
        int most = 1;
        while ((1 << most) <= side && most < 6) {
            ++most;
        }
        if (most < params.numresolution) {
            params.numresolution = most;
        }
    }

    memset(cmpt, 0, sizeof(cmpt));
    for (c = 0; c < comps; ++c) {
        cmpt[c].prec = 8;
        cmpt[c].sgnd = 0;
        cmpt[c].dx = 1;
        cmpt[c].dy = 1;
        cmpt[c].w = (OPJ_UINT32)w;
        cmpt[c].h = (OPJ_UINT32)h;
    }
    image = opj_image_create((OPJ_UINT32)comps, cmpt, comps >= 3 ? OPJ_CLRSPC_SRGB : OPJ_CLRSPC_GRAY);
    if (!image) {
        return 1;
    }
    image->x1 = (OPJ_UINT32)w;
    image->y1 = (OPJ_UINT32)h;
    for (i = 0; i < w * h; ++i) {
        for (c = 0; c < comps; ++c) {
            image->comps[c].data[i] = px[(size_t)i * (size_t)comps + (size_t)c];
        }
    }

    codec = opj_create_compress(OPJ_CODEC_J2K);
    opj_set_error_handler(codec, quiet, NULL);
    opj_set_warning_handler(codec, quiet, NULL);
    opj_set_info_handler(codec, quiet, NULL);
#ifdef PNJ2K_OPJ_COMPONENT_WEIGHTS
    if (weighted && !reversible && comps >= 3) {
        OPJ_FLOAT32 weights[4] = { 1.0f, 0.3f, 0.3f, 1.0f };
        /* A refusal fails the encode, which would otherwise come out
           unweighted under the weighted encoder's name. */
        if (!opj_set_component_weights(codec, comps < 4 ? (OPJ_UINT32)comps : 4u, weights)) {
            goto done;
        }
    }
#endif
    if (!opj_setup_encoder(codec, &params, image)) {
        goto done;
    }
    stream = opj_stream_create(1 << 20, OPJ_FALSE);
    if (!stream) {
        goto done;
    }
    opj_stream_set_user_data(stream, &sink, NULL);
    opj_stream_set_write_function(stream, sink_write);
    opj_stream_set_skip_function(stream, sink_skip);
    opj_stream_set_seek_function(stream, sink_seek);
    if (opj_start_compress(codec, image, stream) && opj_encode(codec, stream)
        && opj_end_compress(codec, stream)) {
        ok = 1;
    }
    opj_stream_destroy(stream);
done:
    opj_destroy_codec(codec);
    opj_image_destroy(image);
    if (!ok) {
        free(sink.data);
        return 1;
    }
    *out = sink.data;
    *out_len = sink.len;
    return 0;
}

void pnj2k_oracle_opj_free(unsigned char *data)
{
    free(data);
}
