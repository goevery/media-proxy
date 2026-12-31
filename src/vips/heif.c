#include "decode.h"

#include <libheif/heif.h>
#include <libheif/heif_brands.h>
#include <libheif/heif_items.h>
#include <libheif/heif_sequences.h>

G_DEFINE_AUTOPTR_CLEANUP_FUNC(heif_context, heif_context_free)
G_DEFINE_AUTOPTR_CLEANUP_FUNC(heif_image_handle, heif_image_handle_release)
G_DEFINE_AUTOPTR_CLEANUP_FUNC(heif_track, heif_track_release)
G_DEFINE_AUTOPTR_CLEANUP_FUNC(heif_decoding_options, heif_decoding_options_free)
G_DEFINE_AUTOPTR_CLEANUP_FUNC(heif_image, heif_image_release)

static uint32_t heif_codec(Buffer input, Buffer *movie);
static int check_items(heif_context *ctx, uint32_t codec, const MediaOptions *options);
static int load_sequence(heif_context *ctx, Buffer movie, uint32_t codec,
                         const MediaOptions *options, VipsImage **image);
static int read_frame(heif_track *track, int width, int height, const MediaOptions *options,
                      VipsImage **image);
static void release_frame(void *frame);
static Buffer track_properties(Buffer movie, uint32_t id);
static void set_track_profile(Buffer fields, VipsImage *image);
static Buffer child(Buffer boxes, const char *name);
static bool next_box(Buffer *boxes, const uint8_t **type, Buffer *contents);

int load_heif(Buffer input, const MediaOptions *options, VipsImage **image, int *format) {
    Buffer movie = {0};
    uint32_t codec = heif_codec(input, &movie);
    if (!codec)
        return MEDIA_INVALID_IMAGE;

    *format = codec == heif_fourcc('a', 'v', '0', '1') ? MEDIA_AVIF : MEDIA_HEIC;
    g_autoptr(heif_context) ctx = heif_context_alloc();
    if (!ctx)
        return MEDIA_FAILED;

    // A track must not switch codecs after we check its sample description.
    if (movie.data)
        heif_context_get_security_limits(ctx)->max_sample_description_box_entries = 1;

    if (heif_context_read_from_memory_without_copy(ctx, input.data, input.length, NULL).code)
        return MEDIA_INVALID_IMAGE;

    int status = check_items(ctx, codec, options);
    if (status != MEDIA_OK)
        return status;
    if (movie.data)
        return load_sequence(ctx, movie, codec, options, image);

    int pages = heif_context_get_number_of_top_level_images(ctx);
    if (pages < 1)
        return MEDIA_INVALID_IMAGE;
    if (pages == 1) {
        // Only use automatic shrink-on-load if it selects this exact loader.
        const char *loader = vips_foreign_find_load_buffer(input.data, input.length);
        return loader && !strcmp(loader, "VipsForeignLoadHeifBuffer") ? MEDIA_OK : MEDIA_INVALID_IMAGE;
    }

    // Collections can mark any page as primary. Select the first instead.
    if (vips_heifload_buffer((void *)input.data, input.length, image, "page", 0, "n", 1,
                             "access", VIPS_ACCESS_SEQUENTIAL, "fail_on", VIPS_FAIL_ON_WARNING, NULL))
        return MEDIA_INVALID_IMAGE;

    return MEDIA_OK;
}

// A movie box needs an image sequence brand, not just a decodable still
// item inside an arbitrary movie. Reject repeated headers and trailing data.
static uint32_t heif_codec(Buffer input, Buffer *movie) {
    const uint8_t *type;
    Buffer brands;
    if (!next_box(&input, &type, &brands) || memcmp(type, "ftyp", 4) ||
        brands.length < 8 || brands.length % 4)
        return 0;

    uint32_t major = be32(brands.data);
    bool generic = major == heif_brand2_mif1 || major == heif_brand2_mif2 || major == heif_brand2_msf1;
    uint32_t codec = 0;
    bool sequence = false;
    for (size_t i = 0; i < brands.length; i += 4) {
        if (i == 4)
            continue; // Minor version.

        uint32_t brand = be32(brands.data + i);
        if (brand == heif_brand2_avis || brand == heif_brand2_hevc ||
            brand == heif_brand2_hevx || brand == heif_brand2_msf1)
            sequence = true;
        if (i && !generic)
            continue;

        if (brand == heif_brand2_avif || brand == heif_brand2_avis)
            codec = heif_fourcc('a', 'v', '0', '1');
        if (brand == heif_brand2_heic || brand == heif_brand2_heix ||
            brand == heif_brand2_hevc || brand == heif_brand2_hevx)
            codec = heif_fourcc('h', 'v', 'c', '1');
    }

    while (input.length) {
        Buffer box;
        if (!next_box(&input, &type, &box) || !memcmp(type, "ftyp", 4))
            return 0;
        if (!memcmp(type, "moov", 4)) {
            if (movie->data)
                return 0;
            *movie = box;
        }
    }

    return sequence == (movie->data != NULL) ? codec : 0;
}

// Check hidden alpha planes and grid tiles too, including padding outside
// the display crop. A sequence need not have a separate still image.
static int check_items(heif_context *ctx, uint32_t codec, const MediaOptions *options) {
    int count = heif_context_get_number_of_items(ctx);
    if (!count)
        return MEDIA_OK;

    g_autofree heif_item_id *ids = g_try_new(heif_item_id, count);
    if (!ids || heif_context_get_list_of_item_IDs(ctx, ids, count) != count)
        return MEDIA_INVALID_IMAGE;

    for (int i = 0; i < count; i++) {
        uint32_t type = heif_item_get_item_type(ctx, ids[i]);
        if (type == heif_fourcc('E', 'x', 'i', 'f') || type == heif_item_type_mime)
            continue;
        if (type != codec && type != heif_fourcc('g', 'r', 'i', 'd'))
            return MEDIA_INVALID_IMAGE;

        g_autoptr(heif_image_handle) handle = NULL;
        if (heif_context_get_image_handle(ctx, ids[i], &handle).code)
            return MEDIA_INVALID_IMAGE;

        int status = check_dimensions(heif_image_handle_get_ispe_width(handle),
                                      heif_image_handle_get_ispe_height(handle), options);
        if (status != MEDIA_OK)
            return status;
    }

    return MEDIA_OK;
}

// libvips exposes HEIF items, not timeline frames. Read one image from the
// sequence itself; its optional poster need not be the first frame.
static int load_sequence(heif_context *ctx, Buffer movie, uint32_t codec,
                         const MediaOptions *options, VipsImage **image) {
    int count = heif_context_number_of_sequence_tracks(ctx);
    g_autofree uint32_t *ids = g_try_new(uint32_t, count);
    if (!ids)
        return MEDIA_INVALID_IMAGE;

    heif_context_get_track_ids(ctx, ids);
    g_autoptr(heif_track) first = NULL;
    uint16_t width = 0, height = 0;
    for (int i = 0; i < count; i++) {
        g_autoptr(heif_track) track = heif_context_get_track(ctx, ids[i]);
        if (!track)
            return MEDIA_INVALID_IMAGE;

        heif_track_type type = heif_track_get_track_handler_type(track);
        if (type == heif_track_type_metadata)
            continue;

        uint16_t w, h;
        if ((type != heif_track_type_image_sequence && type != heif_track_type_auxiliary) ||
            heif_track_get_sample_entry_type_of_first_cluster(track) != codec ||
            heif_track_get_image_resolution(track, &w, &h).code)
            return MEDIA_INVALID_IMAGE;

        int status = check_dimensions(w, h, options);
        if (status != MEDIA_OK)
            return status;
        if (type == heif_track_type_image_sequence && !first) {
            first = g_steal_pointer(&track);
            width = w;
            height = h;
        }
    }

    if (!first)
        return MEDIA_INVALID_IMAGE;

    Buffer properties = track_properties(movie, heif_track_get_id(first));
    if (!properties.data)
        return MEDIA_INVALID_IMAGE;

    heif_security_limits *limits = heif_context_get_security_limits(ctx);
    limits->max_image_size_pixels = MIN(limits->max_image_size_pixels, options->max_input_pixels);
    int status = read_frame(first, width, height, options, image);
    if (status != MEDIA_OK)
        return status;

    set_track_profile(properties, *image);

    return MEDIA_OK;
}

static int read_frame(heif_track *track, int width, int height, const MediaOptions *options,
                      VipsImage **image) {
    g_autoptr(heif_decoding_options) settings = heif_decoding_options_alloc();
    if (!settings)
        return MEDIA_FAILED;

    settings->strict_decoding = 1;
    settings->convert_hdr_to_8bit = 1;
    settings->num_codec_threads = 1;
    g_autoptr(heif_image) frame = NULL;
    if (heif_track_decode_next_image(track, &frame, heif_colorspace_RGB,
                                     heif_chroma_interleaved_RGBA, settings).code || !frame)
        return MEDIA_INVALID_IMAGE;

    // Both the codec and the allocation can pad rows. Borrow the interleaved
    // plane as a wider image and select just the visible rectangle lazily.
    size_t stride;
    const uint8_t *pixels = heif_image_get_plane_readonly2(frame, heif_channel_interleaved, &stride);
    int w = heif_image_get_width(frame, heif_channel_interleaved);
    int h = heif_image_get_height(frame, heif_channel_interleaved);
    if (!pixels || w < width || h < height || stride % 4 || stride / 4 < (size_t)w ||
        stride / 4 > INT_MAX || stride > SIZE_MAX / height)
        return MEDIA_INVALID_IMAGE;

    int status = check_dimensions(w, h, options);
    if (status != MEDIA_OK)
        return status;

    g_autoptr(VipsImage) plane = vips_image_new_from_memory(pixels, stride * height, stride / 4,
                                                           height, 4, VIPS_FORMAT_UCHAR);
    if (!plane)
        return MEDIA_FAILED;

    g_object_set_data_full(G_OBJECT(plane), "heif-frame", g_steal_pointer(&frame), release_frame);

    // Untagged four-band memory would be interpreted as CMYK by the JPEG saver.
    g_autoptr(VipsImage) rgba = NULL;
    if (vips_copy(plane, &rgba, "interpretation", VIPS_INTERPRETATION_sRGB, NULL) ||
        vips_crop(rgba, image, 0, 0, width, height, NULL))
        return MEDIA_FAILED;

    return MEDIA_OK;
}

static void release_frame(void *frame) {
    heif_image_release(frame);
}

// Read the selected track's single visual sample entry, never the poster
// or an auxiliary track. Offsets exclude each box's size and type fields.
static Buffer track_properties(Buffer movie, uint32_t id) {
    const uint8_t *type;
    Buffer track;
    while (next_box(&movie, &type, &track)) {
        if (memcmp(type, "trak", 4))
            continue;

        Buffer header = child(track, "tkhd");
        if (header.length < 16 || header.data[0] > 1)
            return (Buffer){0};

        // Version 1 uses two 64-bit timestamps before the track ID.
        size_t offset = header.data[0] == 1 ? 20 : 12;
        if (header.length < offset + 4 || be32(header.data + offset) != id)
            continue;

        Buffer media = child(track, "mdia");
        Buffer table = child(child(media, "minf"), "stbl");
        Buffer desc = child(table, "stsd");
        if (desc.length < 8 || be32(desc.data + 4) != 1)
            return (Buffer){0};

        // Skip the full-box header, entry count and fixed VisualSampleEntry fields.
        Buffer entries = {desc.data + 8, desc.length - 8};
        Buffer visual;
        if (!next_box(&entries, &type, &visual) || visual.length < 78)
            return (Buffer){0};

        return (Buffer){visual.data + 78, visual.length - 78};
    }

    return (Buffer){0};
}

// RGB conversion consumes matrix and range, but libheif drops the track's
// primaries and transfer function. Pass those on to the common sRGB conversion.
static void set_track_profile(Buffer fields, VipsImage *image) {
    const uint8_t *type;
    const uint8_t *nclx = NULL;
    Buffer color;
    while (next_box(&fields, &type, &color)) {
        if (memcmp(type, "colr", 4) || color.length < 4)
            continue;

        if (!memcmp(color.data, "prof", 4) || !memcmp(color.data, "rICC", 4)) {
            // The compressed input outlives the entire libvips graph.
            vips_image_set_blob(image, VIPS_META_ICC_NAME, NULL, color.data + 4, color.length - 4);
            return;
        }

        if (!memcmp(color.data, "nclx", 4) && color.length >= 11)
            nclx = color.data + 4;
    }

    if (nclx) {
        vips_image_set_int(image, VIPS_META_CICP_COLOUR_PRIMARIES, be16(nclx));
        vips_image_set_int(image, VIPS_META_CICP_TRANSFER_CHARACTERISTICS, be16(nclx + 2));
        vips_image_set_int(image, VIPS_META_CICP_MATRIX_COEFFICIENTS, VIPS_CICP_MATRIX_RGB);
        vips_image_set_int(image, VIPS_META_CICP_FULL_RANGE_FLAG, 1);
    }
}

static Buffer child(Buffer boxes, const char *name) {
    const uint8_t *type;
    Buffer contents;
    while (next_box(&boxes, &type, &contents)) {
        if (!memcmp(type, name, 4))
            return contents;
    }

    return (Buffer){0};
}

static bool next_box(Buffer *boxes, const uint8_t **type, Buffer *contents) {
    if (boxes->length < 8)
        return false;

    size_t header = 8;
    uint64_t length = be32(boxes->data);
    if (length == 0) {
        length = boxes->length;
    } else if (length == 1) {
        header = 16;
        if (boxes->length < header)
            return false;
        length = ((uint64_t)be32(boxes->data + 8) << 32) | be32(boxes->data + 12);
    }

    if (length < header || length > boxes->length)
        return false;

    *type = boxes->data + 4;
    *contents = (Buffer){boxes->data + header, length - header};
    boxes->data += length;
    boxes->length -= length;

    return true;
}
