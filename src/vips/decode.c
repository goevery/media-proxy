#include "decode.h"

#include <jxl/decode.h>
#include <webp/decode.h>

static int prepare_raster(Buffer input, const MediaOptions *options, VipsImage **first,
                          const char **profile, int *format);
static const char *output_profile(VipsImage *header);
static int check_jxl(Buffer input, const MediaOptions *options);

int decode(Buffer input, const MediaOptions *options, VipsImage **image, int *format) {
    const uint8_t *data = input.data;
    if (data[0] == '<' || g_ascii_isspace(data[0]) ||
        (input.length >= 3 && !memcmp(data, "\xef\xbb\xbf", 3))) {
        *format = MEDIA_SVG;
        return render_svg(input, options, image);
    }

    g_autoptr(VipsImage) first = NULL;
    const char *profile = "srgb";
    int status = prepare_raster(input, options, &first, &profile, format);
    if (status != MEDIA_OK)
        return status;

    // An omitted axis must not silently shrink an oversized result to fit
    // the output limit. Keep compressed input for shrink-on-load when possible.
    int width = options->width ? options->width : options->max_input_dimension;
    int height = options->height ? options->height : options->max_input_dimension;
    g_autoptr(VipsImage) fitted = NULL;
    if (first) {
        if (vips_thumbnail_image(first, &fitted, width, "height", height, "size", VIPS_SIZE_DOWN,
                                 "output_profile", output_profile(first), NULL))
            return MEDIA_INVALID_IMAGE;
    } else if (vips_thumbnail_buffer((void *)data, input.length, &fitted, width,
                                     "height", height, "size", VIPS_SIZE_DOWN, "output_profile", profile,
                                     "fail_on", VIPS_FAIL_ON_WARNING, NULL)) {
        return MEDIA_INVALID_IMAGE;
    }

    // Without ICC export libvips leaves CICP samples at their original depth.
    // Reduce standard RGB16 before flattening alpha onto an 8-bit background.
    if (vips_image_get_interpretation(fitted) == VIPS_INTERPRETATION_RGB16) {
        if (vips_colourspace(fitted, image, VIPS_INTERPRETATION_sRGB, NULL))
            return MEDIA_FAILED;
    } else {
        *image = g_steal_pointer(&fitted);
    }

    // KEEP_NONE still writes color signaling, including standalone light levels.
    vips_image_remove(*image, VIPS_META_CICP_COLOUR_PRIMARIES);
    vips_image_remove(*image, VIPS_META_CICP_TRANSFER_CHARACTERISTICS);
    vips_image_remove(*image, VIPS_META_CICP_MATRIX_COEFFICIENTS);
    vips_image_remove(*image, VIPS_META_CICP_FULL_RANGE_FLAG);
    vips_image_remove(*image, VIPS_META_CLLI_MAX_CONTENT_LIGHT_LEVEL);
    vips_image_remove(*image, VIPS_META_CLLI_MAX_FRAME_AVERAGE_LIGHT_LEVEL);

    return MEDIA_OK;
}

int check_dimensions(uint32_t width, uint32_t height, const MediaOptions *options) {
    if (!width || !height)
        return MEDIA_INVALID_IMAGE;

    if (width > options->max_input_dimension || height > options->max_input_dimension ||
        (uint64_t)width * height > options->max_input_pixels)
        return MEDIA_LIMIT_EXCEEDED;

    return MEDIA_OK;
}

// Return the selected image, or leave it NULL for loaders that can shrink
// directly from the validated buffer without selecting a different page.
static int prepare_raster(Buffer input, const MediaOptions *options, VipsImage **first,
                          const char **profile, int *format) {
    // libvips' auto-detection does not recognize the AVIF sequence brand.
    if (input.length >= 12 && !memcmp(input.data + 4, "ftyp", 4))
        return load_heif(input, options, first, format);

    const char *loader = vips_foreign_find_load_buffer(input.data, input.length);
    if (!loader)
        return MEDIA_UNSUPPORTED_FORMAT;

    if (!strcmp(loader, "VipsForeignLoadWebpBuffer")) {
        *format = MEDIA_WEBP;
        // The libvips WebP loader allocates a canvas even for a header read.
        // It composites just the first frame onto that canvas by default.
        WebPBitstreamFeatures features;
        if (!valid_webp(input) ||
            WebPGetFeatures(input.data, input.length, &features) != VP8_STATUS_OK)
            return MEDIA_INVALID_IMAGE;

        return check_dimensions(features.width, features.height, options);
    }

    if (!strcmp(loader, "VipsForeignLoadPngBuffer")) {
        *format = MEDIA_PNG;
        return load_png(input, options, first);
    }

    bool jpeg = !strcmp(loader, "VipsForeignLoadJpegBuffer");
    if (jpeg) {
        *format = MEDIA_JPEG;
        if (!valid_jpeg(input))
            return MEDIA_INVALID_IMAGE;
    } else if (!strcmp(loader, "VipsForeignLoadJxlBuffer")) {
        *format = MEDIA_JXL;
        int status = check_jxl(input, options);
        if (status != MEDIA_OK)
            return status;
    } else if (!strcmp(loader, "VipsForeignLoadNsgifBuffer")) {
        *format = MEDIA_GIF;
        if (!valid_gif(input))
            return MEDIA_INVALID_IMAGE;

        int status = check_dimensions(le16(input.data + 6), le16(input.data + 8), options);
        if (status != MEDIA_OK)
            return status;
    } else if (!strcmp(loader, "VipsForeignLoadTiffBuffer")) {
        *format = MEDIA_TIFF;
    } else {
        return MEDIA_UNSUPPORTED_FORMAT;
    }

    // Select page zero before fitting. thumbnail_buffer can otherwise treat
    // unrelated smaller TIFF pages or sub-IFDs as pyramid levels.
    g_autoptr(VipsImage) header = vips_image_new_from_buffer(
        input.data, input.length, jpeg ? "" : "page=0,n=1",
        "access", VIPS_ACCESS_SEQUENTIAL, "fail_on", VIPS_FAIL_ON_WARNING, NULL);
    if (!header)
        return MEDIA_INVALID_IMAGE;

    int status = check_dimensions(vips_image_get_width(header), vips_image_get_height(header), options);
    if (status != MEDIA_OK)
        return status;

    if (jpeg)
        *profile = output_profile(header);
    else
        *first = g_steal_pointer(&header);

    return MEDIA_OK;
}

// An explicit output profile makes libvips assume untagged data is device
// RGB, even for XYZ or linear samples. Let its colourspace conversion handle
// those images and only request an ICC transform when there is a profile.
static const char *output_profile(VipsImage *header) {
    if (vips_image_get_typeof(header, VIPS_META_CICP_COLOUR_PRIMARIES)) {
        int primaries, transfer, matrix, full;
        if (!vips_image_get_int(header, VIPS_META_CICP_COLOUR_PRIMARIES, &primaries) &&
            !vips_image_get_int(header, VIPS_META_CICP_TRANSFER_CHARACTERISTICS, &transfer) &&
            !vips_image_get_int(header, VIPS_META_CICP_MATRIX_COEFFICIENTS, &matrix) &&
            !vips_image_get_int(header, VIPS_META_CICP_FULL_RANGE_FLAG, &full) &&
            primaries == VIPS_CICP_COLOUR_PRIMARIES_BT709 && transfer == VIPS_CICP_TRANSFER_SRGB &&
            matrix == VIPS_CICP_MATRIX_RGB && full == 1)
            return NULL; // Already full-range sRGB, no round trip through XYZ.

        return "srgb";
    }

    if (!vips_image_get_typeof(header, VIPS_META_ICC_NAME))
        return NULL;

    return vips_image_get_bands(header) < 3 ? "sgrey" : "srgb";
}

// Check the canvas before libvips inspects the frame headers.
static int check_jxl(Buffer input, const MediaOptions *options) {
    JxlDecoder *decoder = JxlDecoderCreate(NULL);
    if (!decoder)
        return MEDIA_FAILED;

    JxlBasicInfo info;
    int status = MEDIA_INVALID_IMAGE;
    if (JxlDecoderSubscribeEvents(decoder, JXL_DEC_BASIC_INFO) == JXL_DEC_SUCCESS &&
        JxlDecoderSetInput(decoder, input.data, input.length) == JXL_DEC_SUCCESS &&
        JxlDecoderProcessInput(decoder) == JXL_DEC_BASIC_INFO &&
        JxlDecoderGetBasicInfo(decoder, &info) == JXL_DEC_SUCCESS)
        status = check_dimensions(info.xsize, info.ysize, options);

    JxlDecoderDestroy(decoder);

    return status;
}
