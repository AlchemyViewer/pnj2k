/* SPDX-License-Identifier: MIT OR Apache-2.0 */

/*
 * Calls every function in pnj2k.h, as a C program linked to the library
 * does: decodes a tiny codestream, an 8x8 greyscale image whose packets
 * are empty, so that it decodes to mid-grey, and encodes an image and
 * decodes it back. It also checks every struct's layout as the compiler
 * sees it.
 *
 * `cargo xtask c-test` builds it as C and as C++ against the static
 * library and runs each with the codestream's path. It exits 0 when every
 * check passes.
 */

#include <pnj2k.h>

#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;

#ifdef __cplusplus
#define LANGUAGE "C++"
#else
#define LANGUAGE "C"
#endif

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

#define CHECK_TRANSCODE(tr, call, want)                                   \
    do {                                                                  \
        pnj2k_status got_ = (call);                                       \
        if (got_ != (want)) {                                             \
            fprintf(stderr, "%s:%d: %s gave %d (%s: %s), not %d\n",       \
                    __FILE__, __LINE__, #call, (int)got_,                 \
                    pnj2k_status_message((uint32_t)got_),                 \
                    pnj2k_transcoder_last_error(tr), (int)(want));        \
            failures++;                                                   \
        }                                                                 \
    } while (0)

/* Checks that field `f` of `t` lies `off` bytes in, straight after the
 * field before it, which ended `end` bytes in. */
#define LAYOUT_FIELD(t, f, off)                                           \
    do {                                                                  \
        CHECK(offsetof(t, f) == (size_t)(off));                           \
        CHECK(end == (size_t)(off));                                      \
        end = (size_t)(off) + sizeof(((t *)0)->f);                        \
    } while (0)

/* Checks that `t` is `n` bytes, ending where its last field does. */
#define LAYOUT_END(t, n)                                                  \
    do {                                                                  \
        CHECK(end == (size_t)(n));                                        \
        CHECK(sizeof(t) == (size_t)(n));                                  \
        end = 0;                                                          \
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
    CHECK(strncmp(pnj2k_version_string(), "ParanoidJ2K ", 12) == 0);
    CHECK(strcmp(pnj2k_version_string() + 12, pnj2k_version()) == 0);
    CHECK(strcmp(pnj2k_status_message(PNJ2K_OK), "success") == 0);
    CHECK(strcmp(pnj2k_status_message(1000), "unknown status") == 0);
}

/* Every struct's size and every field's offset on a 64-bit target: the
 * ABI, the same as the library's own test holds it to. */
static void test_layout(void) {
    size_t end = 0;

    CHECK(sizeof(void *) == 8);

    LAYOUT_FIELD(pnj2k_allocator, struct_size, 0);
    LAYOUT_FIELD(pnj2k_allocator, allocate, 8);
    LAYOUT_FIELD(pnj2k_allocator, deallocate, 16);
    LAYOUT_FIELD(pnj2k_allocator, user, 24);
    LAYOUT_END(pnj2k_allocator, 32);

    LAYOUT_FIELD(pnj2k_parse_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_parse_params, max_area, 8);
    LAYOUT_FIELD(pnj2k_parse_params, max_code_blocks, 16);
    LAYOUT_FIELD(pnj2k_parse_params, max_decoded_bytes, 24);
    LAYOUT_FIELD(pnj2k_parse_params, mode, 32);
    LAYOUT_FIELD(pnj2k_parse_params, max_width, 36);
    LAYOUT_FIELD(pnj2k_parse_params, max_height, 40);
    LAYOUT_FIELD(pnj2k_parse_params, max_components, 44);
    LAYOUT_FIELD(pnj2k_parse_params, max_tiles, 48);
    LAYOUT_FIELD(pnj2k_parse_params, max_progression_volumes, 52);
    LAYOUT_FIELD(pnj2k_parse_params, max_layout_bytes, 56);
    LAYOUT_END(pnj2k_parse_params, 64);

    LAYOUT_FIELD(pnj2k_decode_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_decode_params, parse, 8);
    LAYOUT_FIELD(pnj2k_decode_params, cancel, 16);
    LAYOUT_FIELD(pnj2k_decode_params, reduce, 24);
    LAYOUT_FIELD(pnj2k_decode_params, first_component, 28);
    LAYOUT_FIELD(pnj2k_decode_params, component_count, 32);
    LAYOUT_FIELD(pnj2k_decode_params, format, 36);
    LAYOUT_FIELD(pnj2k_decode_params, flags, 40);
    LAYOUT_FIELD(pnj2k_decode_params, layers, 44);
    LAYOUT_FIELD(pnj2k_decode_params, region_x, 48);
    LAYOUT_FIELD(pnj2k_decode_params, region_y, 52);
    LAYOUT_FIELD(pnj2k_decode_params, region_width, 56);
    LAYOUT_FIELD(pnj2k_decode_params, region_height, 60);
    LAYOUT_FIELD(pnj2k_decode_params, threads, 64);
    LAYOUT_FIELD(pnj2k_decode_params, reserved, 68);
    LAYOUT_FIELD(pnj2k_decode_params, pool, 72);
    LAYOUT_END(pnj2k_decode_params, 80);

    LAYOUT_FIELD(pnj2k_info, struct_size, 0);
    LAYOUT_FIELD(pnj2k_info, width, 8);
    LAYOUT_FIELD(pnj2k_info, height, 12);
    LAYOUT_FIELD(pnj2k_info, x_offset, 16);
    LAYOUT_FIELD(pnj2k_info, y_offset, 20);
    LAYOUT_FIELD(pnj2k_info, components, 24);
    LAYOUT_FIELD(pnj2k_info, precision, 28);
    LAYOUT_FIELD(pnj2k_info, tile_width, 32);
    LAYOUT_FIELD(pnj2k_info, tile_height, 36);
    LAYOUT_FIELD(pnj2k_info, tiles, 40);
    LAYOUT_FIELD(pnj2k_info, levels, 44);
    LAYOUT_FIELD(pnj2k_info, max_reduce, 48);
    LAYOUT_FIELD(pnj2k_info, layers, 52);
    LAYOUT_FIELD(pnj2k_info, progression, 56);
    LAYOUT_FIELD(pnj2k_info, code_block_width, 60);
    LAYOUT_FIELD(pnj2k_info, code_block_height, 64);
    LAYOUT_FIELD(pnj2k_info, profile, 68);
    LAYOUT_FIELD(pnj2k_info, is_signed, 72);
    LAYOUT_FIELD(pnj2k_info, subsampled, 73);
    LAYOUT_FIELD(pnj2k_info, reversible, 74);
    LAYOUT_FIELD(pnj2k_info, colour_transform, 75);
    LAYOUT_FIELD(pnj2k_info, jp2, 76);
    LAYOUT_FIELD(pnj2k_info, ht, 77);
    LAYOUT_FIELD(pnj2k_info, reserved, 78);
    LAYOUT_END(pnj2k_info, 80);

    LAYOUT_FIELD(pnj2k_image, struct_size, 0);
    LAYOUT_FIELD(pnj2k_image, pixels, 8);
    LAYOUT_FIELD(pnj2k_image, size, 16);
    LAYOUT_FIELD(pnj2k_image, stride, 24);
    LAYOUT_FIELD(pnj2k_image, width, 32);
    LAYOUT_FIELD(pnj2k_image, height, 36);
    LAYOUT_FIELD(pnj2k_image, format, 40);
    LAYOUT_FIELD(pnj2k_image, reserved, 44);
    LAYOUT_FIELD(pnj2k_image, release, 48);
    LAYOUT_FIELD(pnj2k_image, release_user, 56);
    LAYOUT_FIELD(pnj2k_image, capacity, 64);
    LAYOUT_END(pnj2k_image, 72);

    LAYOUT_FIELD(pnj2k_reach, struct_size, 0);
    LAYOUT_FIELD(pnj2k_reach, levels, 8);
    LAYOUT_FIELD(pnj2k_reach, complete, 12);
    LAYOUT_FIELD(pnj2k_reach, first, 13);
    LAYOUT_FIELD(pnj2k_reach, layers, 14);
    LAYOUT_END(pnj2k_reach, 80);

    LAYOUT_FIELD(pnj2k_warning, struct_size, 0);
    LAYOUT_FIELD(pnj2k_warning, message, 8);
    LAYOUT_FIELD(pnj2k_warning, offset, 16);
    LAYOUT_FIELD(pnj2k_warning, kind, 24);
    LAYOUT_FIELD(pnj2k_warning, code, 28);
    LAYOUT_FIELD(pnj2k_warning, tile, 32);
    LAYOUT_FIELD(pnj2k_warning, reserved, 36);
    LAYOUT_END(pnj2k_warning, 40);

    LAYOUT_FIELD(pnj2k_plane, struct_size, 0);
    LAYOUT_FIELD(pnj2k_plane, samples, 8);
    LAYOUT_FIELD(pnj2k_plane, stride, 16);
    LAYOUT_FIELD(pnj2k_plane, width, 24);
    LAYOUT_FIELD(pnj2k_plane, height, 28);
    LAYOUT_FIELD(pnj2k_plane, x0, 32);
    LAYOUT_FIELD(pnj2k_plane, y0, 36);
    LAYOUT_FIELD(pnj2k_plane, precision, 40);
    LAYOUT_FIELD(pnj2k_plane, sample_type, 44);
    LAYOUT_FIELD(pnj2k_plane, is_signed, 48);
    LAYOUT_FIELD(pnj2k_plane, reserved, 49);
    LAYOUT_END(pnj2k_plane, 56);

    LAYOUT_FIELD(pnj2k_comment, struct_size, 0);
    LAYOUT_FIELD(pnj2k_comment, data, 8);
    LAYOUT_FIELD(pnj2k_comment, len, 16);
    LAYOUT_FIELD(pnj2k_comment, registration, 24);
    LAYOUT_FIELD(pnj2k_comment, reserved, 28);
    LAYOUT_END(pnj2k_comment, 32);

    LAYOUT_FIELD(pnj2k_component, struct_size, 0);
    LAYOUT_FIELD(pnj2k_component, precision, 8);
    LAYOUT_FIELD(pnj2k_component, dx, 12);
    LAYOUT_FIELD(pnj2k_component, dy, 16);
    LAYOUT_FIELD(pnj2k_component, is_signed, 20);
    LAYOUT_FIELD(pnj2k_component, reserved, 21);
    LAYOUT_END(pnj2k_component, 24);

    LAYOUT_FIELD(pnj2k_encode_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_encode_params, comment, 8);
    LAYOUT_FIELD(pnj2k_encode_params, flags, 16);
    LAYOUT_FIELD(pnj2k_encode_params, content, 20);
    LAYOUT_FIELD(pnj2k_encode_params, weighting, 24);
    LAYOUT_FIELD(pnj2k_encode_params, pixels_per_degree, 28);
    LAYOUT_FIELD(pnj2k_encode_params, resize_width, 32);
    LAYOUT_FIELD(pnj2k_encode_params, resize_height, 36);
    LAYOUT_FIELD(pnj2k_encode_params, rate, 40);
    LAYOUT_FIELD(pnj2k_encode_params, quality_cap, 44);
    LAYOUT_FIELD(pnj2k_encode_params, preset, 48);
    LAYOUT_FIELD(pnj2k_encode_params, threads, 52);
    LAYOUT_FIELD(pnj2k_encode_params, codestream, 56);
    LAYOUT_FIELD(pnj2k_encode_params, jp2, 64);
    LAYOUT_FIELD(pnj2k_encode_params, pool, 72);
    LAYOUT_END(pnj2k_encode_params, 80);

    LAYOUT_FIELD(pnj2k_source, struct_size, 0);
    LAYOUT_FIELD(pnj2k_source, pixels, 8);
    LAYOUT_FIELD(pnj2k_source, size, 16);
    LAYOUT_FIELD(pnj2k_source, stride, 24);
    LAYOUT_FIELD(pnj2k_source, width, 32);
    LAYOUT_FIELD(pnj2k_source, height, 36);
    LAYOUT_FIELD(pnj2k_source, channels, 40);
    LAYOUT_FIELD(pnj2k_source, bits, 44);
    LAYOUT_END(pnj2k_source, 48);

    LAYOUT_FIELD(pnj2k_buffer, struct_size, 0);
    LAYOUT_FIELD(pnj2k_buffer, data, 8);
    LAYOUT_FIELD(pnj2k_buffer, len, 16);
    LAYOUT_FIELD(pnj2k_buffer, capacity, 24);
    LAYOUT_FIELD(pnj2k_buffer, release, 32);
    LAYOUT_FIELD(pnj2k_buffer, release_user, 40);
    LAYOUT_END(pnj2k_buffer, 48);

    LAYOUT_FIELD(pnj2k_layer, struct_size, 0);
    LAYOUT_FIELD(pnj2k_layer, kind, 8);
    LAYOUT_FIELD(pnj2k_layer, reserved, 12);
    LAYOUT_FIELD(pnj2k_layer, value, 16);
    LAYOUT_END(pnj2k_layer, 24);

    LAYOUT_FIELD(pnj2k_progression_change, struct_size, 0);
    LAYOUT_FIELD(pnj2k_progression_change, progression, 8);
    LAYOUT_FIELD(pnj2k_progression_change, resolution_start, 12);
    LAYOUT_FIELD(pnj2k_progression_change, resolution_end, 16);
    LAYOUT_FIELD(pnj2k_progression_change, component_start, 20);
    LAYOUT_FIELD(pnj2k_progression_change, component_end, 24);
    LAYOUT_FIELD(pnj2k_progression_change, layer_end, 28);
    LAYOUT_END(pnj2k_progression_change, 32);

    LAYOUT_FIELD(pnj2k_component_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_component_params, fields, 8);
    LAYOUT_FIELD(pnj2k_component_params, component, 16);
    LAYOUT_FIELD(pnj2k_component_params, levels, 20);
    LAYOUT_FIELD(pnj2k_component_params, reversible, 24);
    LAYOUT_FIELD(pnj2k_component_params, block_width, 28);
    LAYOUT_FIELD(pnj2k_component_params, block_height, 32);
    LAYOUT_FIELD(pnj2k_component_params, block_style, 36);
    LAYOUT_FIELD(pnj2k_component_params, quantisation_style, 40);
    LAYOUT_FIELD(pnj2k_component_params, guard_bits, 44);
    LAYOUT_FIELD(pnj2k_component_params, step, 48);
    LAYOUT_FIELD(pnj2k_component_params, precincts, 56);
    LAYOUT_FIELD(pnj2k_component_params, precinct_count, 64);
    LAYOUT_END(pnj2k_component_params, 72);

    LAYOUT_FIELD(pnj2k_roi, struct_size, 0);
    LAYOUT_FIELD(pnj2k_roi, rects, 8);
    LAYOUT_FIELD(pnj2k_roi, rect_count, 16);
    LAYOUT_FIELD(pnj2k_roi, mask, 24);
    LAYOUT_FIELD(pnj2k_roi, mask_width, 32);
    LAYOUT_FIELD(pnj2k_roi, mask_height, 36);
    LAYOUT_FIELD(pnj2k_roi, components, 40);
    LAYOUT_FIELD(pnj2k_roi, component_count, 48);
    LAYOUT_END(pnj2k_roi, 56);

    LAYOUT_FIELD(pnj2k_codestream_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_codestream_params, fields, 8);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_width, 16);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_height, 20);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_x0, 24);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_y0, 28);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_parts, 32);
    LAYOUT_FIELD(pnj2k_codestream_params, tile_allocation, 36);
    LAYOUT_FIELD(pnj2k_codestream_params, levels, 40);
    LAYOUT_FIELD(pnj2k_codestream_params, colour_transform, 44);
    LAYOUT_FIELD(pnj2k_codestream_params, block_width, 48);
    LAYOUT_FIELD(pnj2k_codestream_params, block_height, 52);
    LAYOUT_FIELD(pnj2k_codestream_params, block_style, 56);
    LAYOUT_FIELD(pnj2k_codestream_params, progression, 60);
    LAYOUT_FIELD(pnj2k_codestream_params, quantisation_style, 64);
    LAYOUT_FIELD(pnj2k_codestream_params, guard_bits, 68);
    LAYOUT_FIELD(pnj2k_codestream_params, markers, 72);
    LAYOUT_FIELD(pnj2k_codestream_params, profile, 76);
    LAYOUT_FIELD(pnj2k_codestream_params, step, 80);
    LAYOUT_FIELD(pnj2k_codestream_params, precincts, 88);
    LAYOUT_FIELD(pnj2k_codestream_params, precinct_count, 96);
    LAYOUT_FIELD(pnj2k_codestream_params, progression_changes, 104);
    LAYOUT_FIELD(pnj2k_codestream_params, progression_change_count, 112);
    LAYOUT_FIELD(pnj2k_codestream_params, layers, 120);
    LAYOUT_FIELD(pnj2k_codestream_params, layer_count, 128);
    LAYOUT_FIELD(pnj2k_codestream_params, components, 136);
    LAYOUT_FIELD(pnj2k_codestream_params, component_count, 144);
    LAYOUT_FIELD(pnj2k_codestream_params, roi, 152);
    LAYOUT_FIELD(pnj2k_codestream_params, comments, 160);
    LAYOUT_FIELD(pnj2k_codestream_params, comment_count, 168);
    LAYOUT_FIELD(pnj2k_codestream_params, registration, 176);
    LAYOUT_FIELD(pnj2k_codestream_params, registration_count, 184);
    LAYOUT_FIELD(pnj2k_codestream_params, ht_sets, 192);
    LAYOUT_FIELD(pnj2k_codestream_params, drop_opaque_alpha, 196);
    LAYOUT_FIELD(pnj2k_codestream_params, weighting_strength, 200);
    LAYOUT_FIELD(pnj2k_codestream_params, alpha_weight, 208);
    LAYOUT_END(pnj2k_codestream_params, 216);

    LAYOUT_FIELD(pnj2k_channel_mapping, struct_size, 0);
    LAYOUT_FIELD(pnj2k_channel_mapping, component, 8);
    LAYOUT_FIELD(pnj2k_channel_mapping, palette_column, 12);
    LAYOUT_END(pnj2k_channel_mapping, 16);

    LAYOUT_FIELD(pnj2k_channel_definition, struct_size, 0);
    LAYOUT_FIELD(pnj2k_channel_definition, channel, 8);
    LAYOUT_FIELD(pnj2k_channel_definition, kind, 12);
    LAYOUT_FIELD(pnj2k_channel_definition, association, 16);
    LAYOUT_FIELD(pnj2k_channel_definition, reserved, 20);
    LAYOUT_END(pnj2k_channel_definition, 24);

    LAYOUT_FIELD(pnj2k_resolution, struct_size, 0);
    LAYOUT_FIELD(pnj2k_resolution, vertical_numerator, 8);
    LAYOUT_FIELD(pnj2k_resolution, vertical_denominator, 12);
    LAYOUT_FIELD(pnj2k_resolution, vertical_exponent, 16);
    LAYOUT_FIELD(pnj2k_resolution, horizontal_numerator, 20);
    LAYOUT_FIELD(pnj2k_resolution, horizontal_denominator, 24);
    LAYOUT_FIELD(pnj2k_resolution, horizontal_exponent, 28);
    LAYOUT_END(pnj2k_resolution, 32);

    LAYOUT_FIELD(pnj2k_jp2_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_jp2_params, flags, 8);
    LAYOUT_FIELD(pnj2k_jp2_params, enumerated, 12);
    LAYOUT_FIELD(pnj2k_jp2_params, icc, 16);
    LAYOUT_FIELD(pnj2k_jp2_params, icc_len, 24);
    LAYOUT_FIELD(pnj2k_jp2_params, palette_columns, 32);
    LAYOUT_FIELD(pnj2k_jp2_params, palette_column_count, 40);
    LAYOUT_FIELD(pnj2k_jp2_params, palette_values, 48);
    LAYOUT_FIELD(pnj2k_jp2_params, palette_value_count, 56);
    LAYOUT_FIELD(pnj2k_jp2_params, mapping, 64);
    LAYOUT_FIELD(pnj2k_jp2_params, mapping_count, 72);
    LAYOUT_FIELD(pnj2k_jp2_params, channels, 80);
    LAYOUT_FIELD(pnj2k_jp2_params, channel_count, 88);
    LAYOUT_FIELD(pnj2k_jp2_params, capture_resolution, 96);
    LAYOUT_FIELD(pnj2k_jp2_params, display_resolution, 104);
    LAYOUT_END(pnj2k_jp2_params, 112);

    LAYOUT_FIELD(pnj2k_component_source, struct_size, 0);
    LAYOUT_FIELD(pnj2k_component_source, samples, 8);
    LAYOUT_FIELD(pnj2k_component_source, size, 16);
    LAYOUT_FIELD(pnj2k_component_source, stride, 24);
    LAYOUT_FIELD(pnj2k_component_source, sample_type, 32);
    LAYOUT_FIELD(pnj2k_component_source, width, 36);
    LAYOUT_FIELD(pnj2k_component_source, height, 40);
    LAYOUT_FIELD(pnj2k_component_source, precision, 44);
    LAYOUT_FIELD(pnj2k_component_source, is_signed, 48);
    LAYOUT_FIELD(pnj2k_component_source, dx, 52);
    LAYOUT_FIELD(pnj2k_component_source, dy, 56);
    LAYOUT_FIELD(pnj2k_component_source, reserved, 60);
    LAYOUT_END(pnj2k_component_source, 64);

    LAYOUT_FIELD(pnj2k_components, struct_size, 0);
    LAYOUT_FIELD(pnj2k_components, width, 8);
    LAYOUT_FIELD(pnj2k_components, height, 12);
    LAYOUT_FIELD(pnj2k_components, x0, 16);
    LAYOUT_FIELD(pnj2k_components, y0, 20);
    LAYOUT_FIELD(pnj2k_components, components, 24);
    LAYOUT_FIELD(pnj2k_components, count, 32);
    LAYOUT_END(pnj2k_components, 40);

    LAYOUT_FIELD(pnj2k_transcode_params, struct_size, 0);
    LAYOUT_FIELD(pnj2k_transcode_params, layers, 8);
    LAYOUT_FIELD(pnj2k_transcode_params, magnitude_bound, 12);
    LAYOUT_FIELD(pnj2k_transcode_params, threads, 16);
    LAYOUT_FIELD(pnj2k_transcode_params, reserved, 20);
    LAYOUT_FIELD(pnj2k_transcode_params, pool, 24);
    LAYOUT_END(pnj2k_transcode_params, 32);

    LAYOUT_FIELD(pnj2k_transcode_report, struct_size, 0);
    LAYOUT_FIELD(pnj2k_transcode_report, code_blocks, 8);
    LAYOUT_FIELD(pnj2k_transcode_report, passes_dropped, 16);
    LAYOUT_FIELD(pnj2k_transcode_report, code_blocks_dropping, 24);
    LAYOUT_FIELD(pnj2k_transcode_report, extra_ht_sets, 32);
    LAYOUT_FIELD(pnj2k_transcode_report, code_blocks_inexact, 40);
    LAYOUT_FIELD(pnj2k_transcode_report, layers_held, 48);
    LAYOUT_FIELD(pnj2k_transcode_report, layers, 52);
    LAYOUT_FIELD(pnj2k_transcode_report, magnitude_bound, 56);
    LAYOUT_FIELD(pnj2k_transcode_report, repairs, 60);
    LAYOUT_END(pnj2k_transcode_report, 64);
}

static void test_probe(const unsigned char *data, size_t len) {
    pnj2k_info info;
    pnj2k_parse_params parse;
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

    /* Under limits, as a parse takes them. */
    memset(&parse, 0, sizeof parse);
    parse.struct_size = sizeof parse;
    info.struct_size = sizeof info;
    CHECK_STATUS(NULL, pnj2k_probe_with_limits(data, len, NULL, &info), PNJ2K_OK);
    CHECK(info.width == 8 && info.height == 8);
    parse.max_width = 7;
    CHECK_STATUS(NULL, pnj2k_probe_with_limits(data, len, &parse, &info),
                 PNJ2K_LIMIT_EXCEEDED);
    parse.max_width = 8;
    CHECK_STATUS(NULL, pnj2k_probe_with_limits(data, len, &parse, &info), PNJ2K_OK);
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

    /* A region of that, reaching past its edge. */
    params.region_x = 1;
    params.region_y = 2;
    params.region_width = 2;
    params.region_height = 5;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
    CHECK(image.width == 2 && image.height == 2 && image.stride == 2);
    CHECK(all_equal(pixels, 4, 128));
    params.region_width = 0;
    params.region_height = 0;

    /* The same, spread over threads. */
    params.threads = 4;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
    CHECK(image.width == 4 && image.height == 4 && image.stride == 4);
    CHECK(all_equal(pixels, 16, 128));
    params.threads = 0;

    /* The same, on a pool's threads: all of them, then two. */
    {
        pnj2k_pool *pool = pnj2k_pool_new(4);
        CHECK(pool != NULL);
        CHECK(pnj2k_pool_threads(pool) >= 1 && pnj2k_pool_threads(pool) <= 4);
        CHECK(pnj2k_pool_threads(NULL) == 0);
        params.pool = pool;
        image.stride = 0;
        CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
        CHECK(image.width == 4 && image.height == 4 && all_equal(pixels, 16, 128));
        params.threads = 2;
        image.stride = 0;
        CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
        CHECK(all_equal(pixels, 16, 128));
        params.threads = 0;
        params.pool = NULL;
        pnj2k_pool_free(pool);
        pnj2k_pool_free(NULL);
    }

    /* sRGB leaves a raw codestream's grey as it is, and is refused with a
       component named. */
    params.flags = PNJ2K_FLIP_ROWS | PNJ2K_SRGB | PNJ2K_UPSAMPLE;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
    CHECK(image.width == 4 && image.height == 4 && all_equal(pixels, 16, 128));
    params.component_count = 1;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image),
                 PNJ2K_INVALID_REQUEST);
    params.component_count = 0;
    params.flags = PNJ2K_FLIP_ROWS;

    /* A format whose channels differ from the components. */
    params.format = PNJ2K_FORMAT_GRAY_ALPHA8;
    image.pixels = rgba;
    image.size = sizeof rgba;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image),
                 PNJ2K_INVALID_REQUEST);
    CHECK(strlen(pnj2k_decoder_last_error(dec)) > 0);

    /* RGBA8 of the grey component: grey in red, green and blue, alpha
       255. */
    params.format = PNJ2K_FORMAT_RGBA8;
    params.reduce = 0;
    image.stride = 0;
    CHECK_STATUS(dec, pnj2k_decode(dec, data, len, &params, &image), PNJ2K_OK);
    CHECK(image.format == PNJ2K_FORMAT_RGBA8 && image.stride == 32);
    {
        size_t i;
        for (i = 0; i < sizeof rgba; i += 4) {
            CHECK(rgba[i] == 128 && rgba[i + 1] == 128 && rgba[i + 2] == 128 &&
                  rgba[i + 3] == 255);
        }
    }
    params.reduce = 1;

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

    /* Where its layers end: how many, then each. */
    {
        uint64_t ends[8];
        size_t count = 0;
        CHECK_STATUS(dec, pnj2k_codestream_layer_ends(dec, cs, data, len, NULL, 0, &count),
                     PNJ2K_OK);
        CHECK(count >= 1 && count <= 8);
        CHECK_STATUS(dec, pnj2k_codestream_layer_ends(dec, cs, data, len, ends, 8, &count),
                     PNJ2K_OK);
        CHECK(ends[0] > 0 && ends[count - 1] <= len);
        CHECK_STATUS(dec, pnj2k_codestream_layer_ends(dec, cs, data, len, ends, 8, NULL),
                     PNJ2K_INVALID_ARGUMENT);
    }

    memset(&info, 0, sizeof info);
    info.struct_size = sizeof info;
    CHECK_STATUS(dec, pnj2k_codestream_info(cs, &info), PNJ2K_OK);
    CHECK(info.components == 1 && info.max_reduce == 1 && !info.ht);
    CHECK(pnj2k_codestream_reduce_for(cs, 4, 4) == 1);
    CHECK(pnj2k_codestream_reduce_for(cs, 5, 4) == 0);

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

    /* Parse again in place, over a prefix and then the whole file, and
     * verify failure leaves the codestream usable. */
    CHECK_STATUS(dec, pnj2k_codestream_parse_again(dec, cs, data, len - 6), PNJ2K_OK);
    CHECK_STATUS(dec, pnj2k_codestream_reach(dec, cs, data, len - 6, &reach), PNJ2K_OK);
    CHECK(!reach.complete);
    CHECK_STATUS(dec, pnj2k_codestream_parse_again(dec, cs, data, len), PNJ2K_OK);
    CHECK_STATUS(dec, pnj2k_codestream_reach(dec, cs, data, len, &reach), PNJ2K_OK);
    CHECK(reach.complete);
    CHECK_STATUS(dec, pnj2k_codestream_parse_again(dec, cs, data, 4), PNJ2K_TRUNCATED);
    CHECK_STATUS(dec, pnj2k_codestream_parse_again(dec, cs, (const unsigned char *)"bad!", 4),
                 PNJ2K_NOT_JPEG2000);
    CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, len, NULL, &image), PNJ2K_OK);
    CHECK(all_equal(pixels, sizeof pixels, 128));

    /* Data that is not what the codestream was parsed from. */
    CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, 8, NULL, &image),
                 PNJ2K_DATA_MISMATCH);

    /* The main header alone, which a parse refuses as truncated, parsed
     * alone: a codestream of no tile-part, which decodes to the same
     * mid-grey with the truncation warned of. */
    pnj2k_codestream_free(cs);
    cs = NULL;
    {
        size_t sot = 2;
        pnj2k_warning w;
        while (sot + 1 < len && !(data[sot] == 0xFF && data[sot + 1] == 0x90)) {
            sot++;
        }
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, data, sot, &parse, &cs), PNJ2K_TRUNCATED);
        CHECK(cs == NULL);
        CHECK_STATUS(dec, pnj2k_codestream_parse_main_header(dec, data, sot, &parse, &cs),
                     PNJ2K_OK);
        CHECK(cs != NULL);
        memset(pixels, 0, sizeof pixels);
        CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, sot, NULL, &image), PNJ2K_OK);
        CHECK(all_equal(pixels, sizeof pixels, 128));
        CHECK(pnj2k_decoder_warning_count(dec) == 1);
        memset(&w, 0, sizeof w);
        w.struct_size = sizeof w;
        CHECK_STATUS(dec, pnj2k_decoder_warning(dec, 0, &w), PNJ2K_OK);
        CHECK(w.kind == PNJ2K_WARNING_TRUNCATED);
    }

    /* The layout limit holds a codestream's reach and decodes. */
    pnj2k_codestream_free(cs);
    cs = NULL;
    parse.max_layout_bytes = 1;
    CHECK_STATUS(dec, pnj2k_codestream_parse(dec, data, len, &parse, &cs), PNJ2K_OK);
    CHECK_STATUS(dec, pnj2k_codestream_reach(dec, cs, data, len, &reach), PNJ2K_LIMIT_EXCEEDED);
    CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, len, NULL, &image),
                 PNJ2K_LIMIT_EXCEEDED);

    pnj2k_codestream_free(cs);
    pnj2k_decoder_free(dec);
}

/* A file that arrives a byte at a time, and the next one after it. */
static void test_stream(const unsigned char *data, size_t len) {
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    pnj2k_stream *stream = pnj2k_stream_new(NULL);
    int file;

    CHECK(stream != NULL);
    for (file = 0; file < 2; file++) {
        uint32_t state = PNJ2K_STREAM_WAITING;
        size_t n;
        CHECK(pnj2k_stream_get_state(stream) == PNJ2K_STREAM_WAITING);
        for (n = 0; n <= len; n++) {
            const pnj2k_codestream *cs;
            CHECK_STATUS(dec, pnj2k_stream_update(dec, stream, data, n), PNJ2K_OK);
            CHECK(pnj2k_stream_get_state(stream) >= state);
            state = pnj2k_stream_get_state(stream);
            cs = pnj2k_stream_codestream(stream);
            CHECK((cs != NULL) == (state != PNJ2K_STREAM_WAITING));
            CHECK(pnj2k_stream_parsed_len(stream) == (cs != NULL ? n : 0));
            if (cs != NULL) {
                unsigned char pixels[64];
                pnj2k_image image = PNJ2K_INIT(pnj2k_image);
                memset(pixels, 0, sizeof pixels);
                image.pixels = pixels;
                image.size = sizeof pixels;
                CHECK_STATUS(dec, pnj2k_codestream_decode(dec, cs, data, n, NULL, &image),
                             PNJ2K_OK);
                CHECK(all_equal(pixels, sizeof pixels, 128));
            }
        }
        CHECK(state == PNJ2K_STREAM_PARSED);
        CHECK_STATUS(dec, pnj2k_stream_update(dec, stream, data, len - 1), PNJ2K_DATA_MISMATCH);
        CHECK(pnj2k_stream_parsed_len(stream) == len);
        pnj2k_stream_reset(stream);
    }

    pnj2k_stream_free(stream);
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

    /* Planes are components, which sRGB does not convert. */
    {
        pnj2k_decode_params params;
        memset(&params, 0, sizeof params);
        params.struct_size = sizeof params;
        params.flags = PNJ2K_SRGB;
        CHECK_STATUS(dec, pnj2k_decode_planes(dec, data, len, &params, &planes),
                     PNJ2K_INVALID_REQUEST);
        CHECK(planes == NULL);
    }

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
    params.preset = PNJ2K_PRESET_SECOND_LIFE;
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
    /* A decode flag is not an encode flag, nor the other way round. */
    params.flags = PNJ2K_FLIP_ROWS;
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_ARGUMENT);
    {
        pnj2k_decode_params flipped;
        memset(&flipped, 0, sizeof flipped);
        flipped.struct_size = sizeof flipped;
        flipped.flags = PNJ2K_ENCODE_FLIP_ROWS;
        memset(&image, 0, sizeof image);
        image.struct_size = sizeof image;
        CHECK_STATUS(dec, pnj2k_decode(dec, out.data, out.len, &flipped, &image),
                     PNJ2K_INVALID_ARGUMENT);
    }
    CHECK(pnj2k_encode(NULL, &src, NULL, &out) == PNJ2K_INVALID_ARGUMENT);
    CHECK(strcmp(pnj2k_encoder_last_error(NULL), "the encoder is NULL") == 0);
    CHECK(strcmp(pnj2k_decoder_last_error(NULL), "the decoder is NULL") == 0);

    /* A comment is UTF-8 text, written in Latin-9: e acute is one byte. */
    params.flags = 0;
    params.comment = "caf\xC3\xA9";
    if (pnj2k_encode(enc, &src, &params, &out) != PNJ2K_OK) {
        fprintf(stderr, "pnj2k_encode: %s\n", pnj2k_encoder_last_error(enc));
        failures++;
    } else {
        pnj2k_codestream *cs = NULL;
        pnj2k_comment com;
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, out.data, out.len, NULL, &cs), PNJ2K_OK);
        memset(&com, 0, sizeof com);
        com.struct_size = sizeof com;
        CHECK_STATUS(dec, pnj2k_codestream_comment(cs, 0, &com), PNJ2K_OK);
        CHECK(com.registration == 1 && com.len == 4 && memcmp(com.data, "caf\xE9", 4) == 0);
        pnj2k_codestream_free(cs);
    }
    pnj2k_buffer_free(&out);
    /* Text Latin-9 does not have, and bytes that are not UTF-8. */
    params.comment = "\xE6\x97\xA5";
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_REQUEST);
    params.comment = "caf\xE9";
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_ARGUMENT);
    CHECK(out.data == NULL);

    /* Spread over threads, the encoder's own and then a pool's, an encode
     * gives the bytes it gives on its caller's thread. */
    params.comment = NULL;
    {
        pnj2k_buffer alone, spread;
        pnj2k_pool *pool = pnj2k_pool_new(2);
        memset(&alone, 0, sizeof alone);
        alone.struct_size = sizeof alone;
        memset(&spread, 0, sizeof spread);
        spread.struct_size = sizeof spread;
        CHECK(pool != NULL);
        CHECK(pnj2k_encode(enc, &src, &params, &alone) == PNJ2K_OK);
        params.threads = 4;
        CHECK(pnj2k_encode(enc, &src, &params, &spread) == PNJ2K_OK);
        CHECK(spread.len == alone.len && memcmp(spread.data, alone.data, alone.len) == 0);
        pnj2k_buffer_free(&spread);
        params.threads = 0;
        params.pool = pool;
        CHECK(pnj2k_encode(enc, &src, &params, &spread) == PNJ2K_OK);
        CHECK(spread.len == alone.len && memcmp(spread.data, alone.data, alone.len) == 0);
        pnj2k_buffer_free(&spread);
        params.pool = NULL;
        pnj2k_buffer_free(&alone);
        pnj2k_pool_free(pool);
    }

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

/* Encodes with Part 1's defaults and codestream parameters past them,
 * into a JP2 file, and a planar 12-bit component, each decoded back
 * exactly. */
static void test_encode_part1(void) {
    enum { W = 40, H = 30 };
    unsigned char rgb[W * H * 3];
    unsigned char back[W * H * 3];
    uint16_t deep[W * H];
    pnj2k_encoder *enc = pnj2k_encoder_new(NULL);
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    pnj2k_source src;
    pnj2k_encode_params params;
    pnj2k_codestream_params cs;
    pnj2k_jp2_params jp2;
    pnj2k_layer layers[2];
    pnj2k_channel_definition defs[3];
    pnj2k_component_source comp;
    pnj2k_components planar;
    pnj2k_buffer out;
    pnj2k_image image;
    pnj2k_info info;
    int i;

    CHECK(enc != NULL && dec != NULL);
    for (i = 0; i < W * H * 3; ++i) {
        rgb[i] = (unsigned char)(i * 7 % 251);
    }
    for (i = 0; i < W * H; ++i) {
        deep[i] = (uint16_t)(i * 37 % 4096);
    }
    memset(&src, 0, sizeof src);
    src.struct_size = sizeof src;
    src.pixels = rgb;
    src.size = sizeof rgb;
    src.width = W;
    src.height = H;
    src.channels = 3;

    memset(layers, 0, sizeof layers);
    for (i = 0; i < 2; ++i) {
        layers[i].struct_size = sizeof layers[i];
    }
    layers[0].kind = PNJ2K_LAYER_BYTES;
    layers[0].value = 1500.0;
    layers[1].kind = PNJ2K_LAYER_ALL;
    memset(&cs, 0, sizeof cs);
    cs.struct_size = sizeof cs;
    cs.fields = PNJ2K_CS_TILES | PNJ2K_CS_LEVELS | PNJ2K_CS_LAYERS | PNJ2K_CS_MARKERS;
    cs.tile_width = 32;
    cs.tile_height = 32;
    cs.levels = 2;
    cs.layers = layers;
    cs.layer_count = 2;
    cs.markers = PNJ2K_MARKER_SOP | PNJ2K_MARKER_EPH;

    memset(defs, 0, sizeof defs);
    for (i = 0; i < 3; ++i) {
        defs[i].struct_size = sizeof defs[i];
        defs[i].channel = (uint32_t)i;
        defs[i].association = (uint32_t)(i + 1);
    }
    memset(&jp2, 0, sizeof jp2);
    jp2.struct_size = sizeof jp2;
    jp2.channels = defs;
    jp2.channel_count = 3;

    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.flags = PNJ2K_ENCODE_REVERSIBLE;
    params.codestream = &cs;
    params.jp2 = &jp2;
    memset(&out, 0, sizeof out);
    out.struct_size = sizeof out;
    CHECK_STATUS(NULL, pnj2k_encode(enc, &src, &params, &out), PNJ2K_OK);
    if (out.data) {
        memset(&info, 0, sizeof info);
        info.struct_size = sizeof info;
        CHECK_STATUS(NULL, pnj2k_probe(out.data, out.len, &info), PNJ2K_OK);
        CHECK(info.jp2 && info.tiles == 2 && info.levels == 2 && info.layers == 2);
        memset(&image, 0, sizeof image);
        image.struct_size = sizeof image;
        image.pixels = back;
        image.size = sizeof back;
        CHECK_STATUS(dec, pnj2k_decode(dec, out.data, out.len, NULL, &image), PNJ2K_OK);
        CHECK(memcmp(back, rgb, sizeof rgb) == 0);
    }
    pnj2k_buffer_free(&out);

    /* One planar component of 12 bits, its rows of uint16_t. */
    memset(&comp, 0, sizeof comp);
    comp.struct_size = sizeof comp;
    comp.samples = deep;
    comp.size = sizeof deep;
    comp.sample_type = PNJ2K_SAMPLES_U16;
    comp.width = W;
    comp.height = H;
    comp.precision = 12;
    memset(&planar, 0, sizeof planar);
    planar.struct_size = sizeof planar;
    planar.width = W;
    planar.height = H;
    planar.components = &comp;
    planar.count = 1;
    params.codestream = NULL;
    params.jp2 = NULL;
    CHECK_STATUS(NULL, pnj2k_encode_components(enc, &planar, &params, &out), PNJ2K_OK);
    if (out.data) {
        pnj2k_planes *planes = NULL;
        pnj2k_plane plane;
        pnj2k_buffer again;
        CHECK_STATUS(dec, pnj2k_decode_planes(dec, out.data, out.len, NULL, &planes), PNJ2K_OK);
        memset(&plane, 0, sizeof plane);
        plane.struct_size = sizeof plane;
        CHECK_STATUS(NULL, pnj2k_planes_get(planes, 0, &plane), PNJ2K_OK);
        CHECK(plane.precision == 12 && plane.sample_type == PNJ2K_SAMPLES_I32);
        if (plane.samples) {
            const int32_t *s = (const int32_t *)plane.samples;
            int same = 1;
            for (i = 0; i < W * H; ++i) {
                same &= s[(i / W) * (plane.stride / 4) + i % W] == deep[i];
            }
            CHECK(same);
        }
        /* The plane encodes to the same bytes by copying its fields. */
        comp.samples = plane.samples;
        comp.size = plane.stride * plane.height;
        comp.stride = plane.stride;
        comp.sample_type = plane.sample_type;
        comp.width = plane.width;
        comp.height = plane.height;
        comp.precision = plane.precision;
        comp.is_signed = plane.is_signed;
        memset(&again, 0, sizeof again);
        again.struct_size = sizeof again;
        CHECK_STATUS(NULL, pnj2k_encode_components(enc, &planar, &params, &again), PNJ2K_OK);
        CHECK(again.len == out.len && again.data
              && memcmp(again.data, out.data, out.len) == 0);
        pnj2k_buffer_free(&again);
        comp.sample_type = PNJ2K_SAMPLES_F32;
        CHECK(pnj2k_encode_components(enc, &planar, &params, &again) == PNJ2K_INVALID_ARGUMENT);
        pnj2k_planes_free(planes);
    }
    pnj2k_buffer_free(&out);

    /* A field this library does not have, and a preset it does not know. */
    cs.fields = (uint64_t)1 << 40;
    params.codestream = &cs;
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_ARGUMENT);
    params.codestream = NULL;
    params.preset = 7;
    CHECK(pnj2k_encode(enc, &src, &params, &out) == PNJ2K_INVALID_ARGUMENT);

    pnj2k_encoder_free(enc);
    pnj2k_decoder_free(dec);
}

/* Transcodes `data`, `len` bytes, as `cs` holds it, with `tp` into `out`,
 * and decodes the output into `pixels` of `size` bytes: 0 on success. */
static int transcode_and_decode(pnj2k_transcoder *tr, pnj2k_decoder *dec,
                                const pnj2k_codestream *cs, const unsigned char *data,
                                size_t len, const pnj2k_transcode_params *tp,
                                pnj2k_transcode_report *report, pnj2k_buffer *out,
                                unsigned char *pixels, size_t size) {
    pnj2k_image image;
    if (pnj2k_transcode(tr, cs, data, len, tp, out, report) != PNJ2K_OK) {
        fprintf(stderr, "pnj2k_transcode: %s\n", pnj2k_transcoder_last_error(tr));
        return -1;
    }
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image;
    image.pixels = pixels;
    image.size = size;
    if (pnj2k_decode(dec, out->data, out->len, NULL, &image) != PNJ2K_OK) {
        fprintf(stderr, "pnj2k_decode: %s\n", pnj2k_decoder_last_error(dec));
        return -1;
    }
    return 0;
}

/* Transcodes a lossless Part 1 codestream of two layers to HTJ2K, with
 * each form of layers, on threads and a pool, and a JP2 file to a JPH
 * file, each decoding to the input's pixels, through a counting allocator;
 * refuses bad arguments; passes an HTJ2K codestream through; repairs a
 * colour transform of one component and transcodes it strictly where it
 * was parsed strictly; and warns of a prefix's truncation. */
static void test_transcode(const unsigned char *tiny, size_t tiny_len) {
    enum { W = 40, H = 30 };
    unsigned char rgb[W * H * 3];
    unsigned char before[W * H * 3];
    unsigned char after[W * H * 3];
    unsigned char *mixed;
    struct counts counts = { 0, 0, 0 };
    pnj2k_allocator alloc;
    pnj2k_encoder *enc = pnj2k_encoder_new(NULL);
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    pnj2k_transcoder *tr;
    pnj2k_source src;
    pnj2k_encode_params params;
    pnj2k_codestream_params cs_params;
    pnj2k_jp2_params jp2;
    pnj2k_parse_params strict;
    pnj2k_layer layers[2];
    pnj2k_buffer part1, file, out, spread;
    pnj2k_codestream *cs = NULL;
    pnj2k_codestream *ht = NULL;
    pnj2k_transcode_params tp;
    pnj2k_transcode_report report;
    pnj2k_warning w;
    pnj2k_image image;
    pnj2k_pool *pool;
    size_t cod;
    int i;

    CHECK(enc != NULL && dec != NULL);
    for (i = 0; i < W * H * 3; ++i) {
        rgb[i] = (unsigned char)(i * 13 % 251);
    }
    memset(&src, 0, sizeof src);
    src.struct_size = sizeof src;
    src.pixels = rgb;
    src.size = sizeof rgb;
    src.width = W;
    src.height = H;
    src.channels = 3;
    memset(layers, 0, sizeof layers);
    for (i = 0; i < 2; ++i) {
        layers[i].struct_size = sizeof layers[i];
    }
    layers[0].kind = PNJ2K_LAYER_BYTES;
    layers[0].value = 1200.0;
    layers[1].kind = PNJ2K_LAYER_ALL;
    memset(&cs_params, 0, sizeof cs_params);
    cs_params.struct_size = sizeof cs_params;
    cs_params.fields = PNJ2K_CS_LAYERS | PNJ2K_CS_CODE_BLOCKS;
    cs_params.layers = layers;
    cs_params.layer_count = 2;
    cs_params.block_width = 16;
    cs_params.block_height = 16;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.flags = PNJ2K_ENCODE_REVERSIBLE;
    params.codestream = &cs_params;
    memset(&part1, 0, sizeof part1);
    part1.struct_size = sizeof part1;
    CHECK_STATUS(NULL, pnj2k_encode(enc, &src, &params, &part1), PNJ2K_OK);
    memset(&jp2, 0, sizeof jp2);
    jp2.struct_size = sizeof jp2;
    params.jp2 = &jp2;
    memset(&file, 0, sizeof file);
    file.struct_size = sizeof file;
    CHECK_STATUS(NULL, pnj2k_encode(enc, &src, &params, &file), PNJ2K_OK);

    memset(&alloc, 0, sizeof alloc);
    alloc.struct_size = sizeof alloc;
    alloc.allocate = count_alloc;
    alloc.deallocate = count_free;
    alloc.user = &counts;
    tr = pnj2k_transcoder_new(&alloc);
    CHECK(tr != NULL);
    memset(&out, 0, sizeof out);
    out.struct_size = sizeof out;
    memset(&spread, 0, sizeof spread);
    spread.struct_size = sizeof spread;
    memset(&report, 0, sizeof report);
    report.struct_size = sizeof report;
    memset(&tp, 0, sizeof tp);
    tp.struct_size = sizeof tp;

    if (tr && part1.data && file.data) {
        memset(&image, 0, sizeof image);
        image.struct_size = sizeof image;
        image.pixels = before;
        image.size = sizeof before;
        CHECK_STATUS(dec, pnj2k_decode(dec, part1.data, part1.len, NULL, &image), PNJ2K_OK);
        CHECK(memcmp(before, rgb, sizeof rgb) == 0);
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, part1.data, part1.len, NULL, &cs),
                     PNJ2K_OK);

        /* One layer, the default, with no parameters. */
        memset(after, 0, sizeof after);
        CHECK(transcode_and_decode(tr, dec, cs, part1.data, part1.len, NULL, &report, &out,
                                   after, sizeof after) == 0);
        CHECK(memcmp(after, before, sizeof before) == 0);
        CHECK(report.layers == 1 && report.layers_held == 2 && report.code_blocks > 0);
        CHECK(report.passes_dropped == 0 && report.repairs == 0);
        CHECK(pnj2k_transcoder_last_error(tr)[0] == '\0');
        CHECK(pnj2k_transcoder_warning_count(tr) == 0);
        CHECK(counts.allocs == 1 && counts.live == out.capacity);

        /* The same from the file's bytes, in one call. */
        {
            pnj2k_buffer once = PNJ2K_INIT(pnj2k_buffer);
            pnj2k_transcode_report said = PNJ2K_INIT(pnj2k_transcode_report);
            CHECK(once.data == NULL && once.release == NULL && said.layers == 0);
            CHECK_TRANSCODE(tr, pnj2k_transcode_data(tr, part1.data, part1.len, NULL, NULL,
                                                     &once, &said), PNJ2K_OK);
            CHECK(once.len == out.len && memcmp(once.data, out.data, out.len) == 0);
            CHECK(said.layers == report.layers && said.code_blocks == report.code_blocks);
            pnj2k_buffer_free(&once);
            CHECK_TRANSCODE(tr, pnj2k_transcode_data(tr, part1.data, 1, NULL, NULL, &once, NULL),
                            PNJ2K_TRUNCATED);
        }

        /* Spread over threads, the transcoder's own and then a pool's, a
         * transcode gives the bytes it gives on its caller's thread. */
        tp.threads = 4;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &spread, NULL),
                        PNJ2K_OK);
        CHECK(spread.len == out.len && memcmp(spread.data, out.data, out.len) == 0);
        pnj2k_buffer_free(&spread);
        pool = pnj2k_pool_new(2);
        CHECK(pool != NULL);
        tp.threads = 0;
        tp.pool = pool;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &spread, NULL),
                        PNJ2K_OK);
        CHECK(spread.len == out.len && memcmp(spread.data, out.data, out.len) == 0);
        pnj2k_buffer_free(&spread);
        tp.pool = NULL;
        pnj2k_pool_free(pool);

        /* A buffer still holding a transcode's bytes is refused. */
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, NULL, &out, NULL),
                        PNJ2K_INVALID_ARGUMENT);

        /* An HTJ2K codestream, the transcode's own, passes through as it
         * is, which carries whatever it has. */
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, out.data, out.len, NULL, &ht), PNJ2K_OK);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, ht, out.data, out.len, NULL, &spread, &report),
                        PNJ2K_OK);
        CHECK(spread.len == out.len && memcmp(spread.data, out.data, out.len) == 0);
        CHECK(report.repairs == PNJ2K_TRANSCODE_PASSED_THROUGH);
        CHECK((report.repairs & PNJ2K_TRANSCODE_CARRIED) != 0);
        CHECK(pnj2k_transcoder_warning_count(tr) == 0);
        pnj2k_buffer_free(&spread);
        pnj2k_codestream_free(ht);
        pnj2k_buffer_free(&out);

        /* The input's layers, as T.814 8.8 keeps them and each decoding to
         * the input's. */
        tp.layers = PNJ2K_TRANSCODE_LAYERS_KEPT;
        memset(after, 0, sizeof after);
        CHECK(transcode_and_decode(tr, dec, cs, part1.data, part1.len, &tp, &report, &out,
                                   after, sizeof after) == 0);
        CHECK(memcmp(after, before, sizeof before) == 0 && report.layers == 2);
        pnj2k_buffer_free(&out);
        tp.layers = PNJ2K_TRANSCODE_LAYERS_EXACT;
        memset(after, 0, sizeof after);
        CHECK(transcode_and_decode(tr, dec, cs, part1.data, part1.len, &tp, &report, &out,
                                   after, sizeof after) == 0);
        CHECK(memcmp(after, before, sizeof before) == 0 && report.layers == 2);
        pnj2k_buffer_free(&out);

        /* A magnitude bound the output keeps to, and values refused. */
        tp.layers = PNJ2K_TRANSCODE_LAYERS_ONE;
        tp.magnitude_bound = 20;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &out, &report),
                        PNJ2K_OK);
        CHECK(report.magnitude_bound <= 20);
        pnj2k_buffer_free(&out);
        tp.magnitude_bound = 7;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &out, &report),
                        PNJ2K_INVALID_REQUEST);
        CHECK(pnj2k_transcoder_last_error(tr)[0] != '\0');
        tp.magnitude_bound = 0;
        tp.layers = 9;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &out, NULL),
                        PNJ2K_INVALID_ARGUMENT);
        tp.layers = 0;
        tp.reserved = 1;
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, &tp, &out, NULL),
                        PNJ2K_INVALID_ARGUMENT);
        tp.reserved = 0;
        CHECK(out.data == NULL);

        /* No transcoder, codestream, data or buffer; other data. */
        CHECK(pnj2k_transcode(NULL, cs, part1.data, part1.len, NULL, &out, NULL)
              == PNJ2K_INVALID_ARGUMENT);
        CHECK(strcmp(pnj2k_transcoder_last_error(NULL), "the transcoder is NULL") == 0);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, NULL, part1.data, part1.len, NULL, &out, NULL),
                        PNJ2K_INVALID_ARGUMENT);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, NULL, part1.len, NULL, &out, NULL),
                        PNJ2K_INVALID_ARGUMENT);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, part1.data, part1.len, NULL, NULL, NULL),
                        PNJ2K_INVALID_ARGUMENT);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, tiny, tiny_len, NULL, &out, NULL),
                        PNJ2K_DATA_MISMATCH);
        CHECK(out.data == NULL);
        pnj2k_codestream_free(cs);
        cs = NULL;

        /* A JP2 file gives a JPH file of the same pixels. */
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, file.data, file.len, NULL, &cs), PNJ2K_OK);
        memset(after, 0, sizeof after);
        CHECK(transcode_and_decode(tr, dec, cs, file.data, file.len, NULL, NULL, &out, after,
                                   sizeof after) == 0);
        CHECK(memcmp(after, before, sizeof before) == 0);
        CHECK(out.len > 8 && memcmp(out.data + 4, "jP  ", 4) == 0);
        pnj2k_buffer_free(&out);
        pnj2k_codestream_free(cs);
        cs = NULL;
    }
    pnj2k_buffer_free(&part1);
    pnj2k_buffer_free(&file);

    /* A colour transform named for one component, which a lenient
     * transcode writes as none, a repair it reports beside the warning a
     * lenient decode gives, and a strict one refuses: SGcod's byte, eight
     * on from the COD marker. */
    mixed = (unsigned char *)malloc(tiny_len);
    CHECK(mixed != NULL);
    if (mixed && tr) {
        memcpy(mixed, tiny, tiny_len);
        for (cod = 0; cod + 9 < tiny_len && !(mixed[cod] == 0xFF && mixed[cod + 1] == 0x52);
             cod++) {
        }
        mixed[cod + 8] = 1;
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, mixed, tiny_len, NULL, &cs), PNJ2K_OK);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, mixed, tiny_len, NULL, &out, &report),
                        PNJ2K_OK);
        CHECK(report.repairs == PNJ2K_TRANSCODE_COLOUR_TRANSFORM);
        CHECK((report.repairs & PNJ2K_TRANSCODE_CARRIED) == 0);
        CHECK(pnj2k_transcoder_warning_count(tr) == 1);
        memset(&w, 0, sizeof w);
        w.struct_size = sizeof w;
        CHECK_TRANSCODE(tr, pnj2k_transcoder_warning(tr, 0, &w), PNJ2K_OK);
        CHECK(w.kind == PNJ2K_WARNING_COLOUR_TRANSFORM_SKIPPED && w.tile == 0);
        pnj2k_buffer_free(&out);
        pnj2k_codestream_free(cs);
        cs = NULL;
        memset(&strict, 0, sizeof strict);
        strict.struct_size = sizeof strict;
        strict.mode = PNJ2K_MODE_STRICT;
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, mixed, tiny_len, &strict, &cs), PNJ2K_OK);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, mixed, tiny_len, NULL, &out, NULL),
                        PNJ2K_STRICT);
        CHECK(out.data == NULL);
        pnj2k_codestream_free(cs);
        cs = NULL;
    }
    free(mixed);

    /* A prefix, its EOC marker cut, which a transcode warns of as a decode
     * does. */
    if (tr) {
        CHECK_STATUS(dec, pnj2k_codestream_parse(dec, tiny, tiny_len - 2, NULL, &cs), PNJ2K_OK);
        CHECK_TRANSCODE(tr, pnj2k_transcode(tr, cs, tiny, tiny_len - 2, NULL, &out, &report),
                        PNJ2K_OK);
        CHECK(report.layers_held == 1 && report.repairs == 0);
        CHECK(pnj2k_transcoder_warning_count(tr) == 1);
        memset(&w, 0, sizeof w);
        w.struct_size = sizeof w;
        CHECK_TRANSCODE(tr, pnj2k_transcoder_warning(tr, 0, &w), PNJ2K_OK);
        CHECK(w.kind == PNJ2K_WARNING_TRUNCATED && w.message && strlen(w.message) > 0);
        CHECK(pnj2k_transcoder_warning(tr, 1, &w) == PNJ2K_INVALID_ARGUMENT);
        pnj2k_buffer_free(&out);
        pnj2k_codestream_free(cs);
    }

    pnj2k_transcoder_free(tr);
    pnj2k_transcoder_free(NULL);
    CHECK(counts.allocs == counts.frees && counts.live == 0);
    pnj2k_encoder_free(enc);
    pnj2k_decoder_free(dec);
}

int main(int argc, char **argv) {
    size_t len = 0;
    unsigned char *data;

    if (argc != 2) {
        fprintf(stderr, "usage: %s <the tiny codestream>\n", argv[0]);
        return 2;
    }
    data = read_file(argv[1], &len);
    if (!data || len < 16) {
        fprintf(stderr, "cannot read %s\n", argv[1]);
        return 2;
    }

    test_version();
    test_layout();
    test_probe(data, len);
    test_decode(data, len);
    test_codestream(data, len);
    test_stream(data, len);
    test_planes(data, len);
    test_cancel(data, len);
    test_encode();
    test_encode_part1();
    test_transcode(data, len);

    free(data);
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    printf("pnj2k %s: every C API check passed, compiled as %s\n", pnj2k_version(), LANGUAGE);
    return 0;
}
