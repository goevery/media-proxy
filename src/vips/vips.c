#include "vips.h"

#include <errno.h>
#include <vips/vips.h>
#include <webp/decode.h>

static gint64 write_output(VipsTargetCustom *target, const void *data,
                           gint64 length, MediaOutput *output);

int media_init(void) {
    if (VIPS_INIT("media-proxy") || !vips_icc_present() ||
        !vips_type_find("VipsOperation", "jpegload_buffer") ||
        !vips_type_find("VipsOperation", "pngload_buffer") ||
        !vips_type_find("VipsOperation", "webpload_buffer") ||
        !vips_type_find("VipsOperation", "webpsave_target"))
        return MEDIA_FAILED;

    // Cached operations must not outlive the borrowed input buffer.
    vips_cache_set_max(0);
    vips_concurrency_set(1);

    // Header inspection and thumbnailing both select a loader from the bytes.
    vips_operation_block_set("VipsForeignLoad", TRUE);
    vips_operation_block_set("VipsForeignLoadJpeg", FALSE);
    vips_operation_block_set("VipsForeignLoadPng", FALSE);
    vips_operation_block_set("VipsForeignLoadWebp", FALSE);

    return MEDIA_OK;
}

int media_to_webp(const uint8_t *input, size_t length,
                  uint32_t max_width, uint32_t max_height,
                  uint32_t max_input_dimension, uint64_t max_input_pixels,
                  uint32_t max_output_dimension, MediaOutput *output) {
    VipsImage *image = NULL;
    VipsTargetCustom *target = NULL;
    int status = MEDIA_INVALID_IMAGE;

    uint32_t width, height;
    if (vips_foreign_is_a_buffer("webpload_buffer", input, length)) {
        // The libvips WebP loader allocates an RGBA canvas even for a header
        // read. Check the dimensions with libwebp before that allocation.
        WebPBitstreamFeatures features;
        if (WebPGetFeatures(input, length, &features) != VP8_STATUS_OK || features.has_animation)
            goto done;

        width = features.width;
        height = features.height;
    } else {
        VipsImage *header = vips_image_new_from_buffer(input, length, "",
                                                       "fail_on", VIPS_FAIL_ON_WARNING, NULL);
        if (!header)
            goto done;

        width = vips_image_get_width(header);
        height = vips_image_get_height(header);
        VIPS_UNREF(header);
    }

    if (width > max_input_dimension || height > max_input_dimension ||
        (uint64_t)width * height > max_input_pixels) {
        status = MEDIA_LIMIT_EXCEEDED;
        goto done;
    }

    // Pass the compressed input so JPEG and WebP can shrink on load.
    if (vips_thumbnail_buffer((void *)input, length, &image, (int)max_width,
                              "height", (int)max_height, "size", VIPS_SIZE_DOWN,
                              "output_profile", "srgb", "fail_on", VIPS_FAIL_ON_WARNING, NULL))
        goto done;

    output->width = vips_image_get_width(image);
    output->height = vips_image_get_height(image);
    if (output->width > max_width || output->height > max_height ||
        output->width > max_output_dimension || output->height > max_output_dimension) {
        status = MEDIA_LIMIT_EXCEEDED;
        goto done;
    }

    status = MEDIA_FAILED;
    target = vips_target_custom_new();
    if (!target)
        goto done;

    g_signal_connect(target, "write", G_CALLBACK(write_output), output);
    if (!vips_webpsave_target(image, VIPS_TARGET(target), "Q", 79, "effort", 4,
                              "keep", VIPS_FOREIGN_KEEP_NONE, NULL))
        status = MEDIA_OK;

    g_signal_handlers_disconnect_by_data(target, output);

done:
    VIPS_UNREF(target);
    VIPS_UNREF(image);

    if (status != MEDIA_OK)
        vips_error_clear();

    return status;
}

static gint64 write_output(VipsTargetCustom *target, const void *data,
                           gint64 length, MediaOutput *output) {
    (void)target;

    if (length < 0 || !output->write(output->context, data, (size_t)length)) {
        errno = EFBIG;

        return -1;
    }

    return length;
}
