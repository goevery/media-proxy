#include "decode.h"

#include <errno.h>
#include <libheif/heif.h>

static int encode(VipsImage *image, const MediaOptions *options, MediaOutput *output);
static int save(VipsImage *image, VipsTarget *target, int format);
static gint64 write_output(VipsTargetCustom *target, const void *data,
                           gint64 length, MediaOutput *output);

int media_init(void) {
    static const char *const operations[] = {
        "jpegload_buffer", "pngload_buffer", "webpload_buffer", "heifload_buffer",
        "gifload_buffer", "tiffload_buffer", "jxlload_buffer", "svgload_buffer",
        "jpegsave_target", "pngsave_target", "webpsave_target", "heifsave_target",
    };

    // HEIF operations alone don't guarantee the codec plugins are installed.
    if (VIPS_INIT("media-proxy") || !vips_icc_present() ||
        heif_init(NULL).code != heif_error_Ok ||
        !heif_have_decoder_for_format(heif_compression_AV1) ||
        !heif_have_encoder_for_format(heif_compression_AV1) ||
        !heif_have_decoder_for_format(heif_compression_HEVC))
        return MEDIA_FAILED;

    for (size_t i = 0; i < G_N_ELEMENTS(operations); i++) {
        if (!vips_type_find("VipsOperation", operations[i]))
            return MEDIA_FAILED;
    }

    // Cached operations must not outlive the borrowed input buffer.
    vips_cache_set_max(0);
    vips_concurrency_set(1);

    // Allow only the raster loaders needed for automatic shrink-on-load.
    vips_operation_block_set("VipsForeignLoad", TRUE);
    vips_operation_block_set("VipsForeignLoadJpeg", FALSE);
    vips_operation_block_set("VipsForeignLoadPng", FALSE);
    vips_operation_block_set("VipsForeignLoadWebp", FALSE);
    vips_operation_block_set("VipsForeignLoadHeif", FALSE);
    vips_operation_block_set("VipsForeignLoadNsgif", FALSE);
    vips_operation_block_set("VipsForeignLoadTiff", FALSE);
    vips_operation_block_set("VipsForeignLoadJxl", FALSE);

    // Only the explicit SVG memory loader is needed after XML validation.
    vips_operation_block_set("VipsForeignLoadSvgBuffer", FALSE);

    return MEDIA_OK;
}

int media_transform(const uint8_t *data, size_t length,
                    const MediaOptions *options, MediaOutput *output) {
    if (options->width > INT_MAX || options->height > INT_MAX ||
        options->max_input_dimension > INT_MAX || options->max_output_dimension > INT_MAX ||
        length > INT_MAX)
        return MEDIA_LIMIT_EXCEEDED;

    if (!length)
        return MEDIA_INVALID_IMAGE;

    g_autoptr(VipsImage) image = NULL;
    int status = decode((Buffer){data, length}, options, &image, &output->input_format);
    if (status == MEDIA_OK)
        status = encode(image, options, output);

    if (status != MEDIA_OK)
        vips_error_clear();

    return status;
}

static int encode(VipsImage *image, const MediaOptions *options, MediaOutput *output) {
    output->width = vips_image_get_width(image);
    output->height = vips_image_get_height(image);
    if (output->width > options->max_output_dimension ||
        output->height > options->max_output_dimension ||
        (options->width && output->width > options->width) ||
        (options->height && output->height > options->height))
        return MEDIA_LIMIT_EXCEEDED;

    g_autoptr(VipsTargetCustom) target = vips_target_custom_new();
    if (!target)
        return MEDIA_FAILED;

    g_signal_connect(target, "write", G_CALLBACK(write_output), output);
    int result = save(image, VIPS_TARGET(target), options->format);
    g_signal_handlers_disconnect_by_data(target, output);

    return result ? MEDIA_FAILED : MEDIA_OK;
}

static int save(VipsImage *image, VipsTarget *target, int format) {
    switch (format) {
    case MEDIA_JPEG: {
        g_autoptr(VipsArrayDouble) white = vips_array_double_newv(1, 255.0);

        return vips_jpegsave_target(image, target, "Q", 80, "background", white,
                                    "keep", VIPS_FOREIGN_KEEP_NONE, NULL);
    }
    case MEDIA_PNG:
        return vips_pngsave_target(image, target, "compression", 6,
                                   "keep", VIPS_FOREIGN_KEEP_NONE, NULL);
    case MEDIA_WEBP:
        return vips_webpsave_target(image, target, "Q", 79, "effort", 4,
                                    "keep", VIPS_FOREIGN_KEEP_NONE, NULL);
    case MEDIA_AVIF:
        return vips_heifsave_target(image, target, "compression", VIPS_FOREIGN_HEIF_COMPRESSION_AV1,
                                    "Q", 63, "effort", 1, "bitdepth", 8,
                                    "keep", VIPS_FOREIGN_KEEP_NONE, NULL);
    default:
        return -1;
    }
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
