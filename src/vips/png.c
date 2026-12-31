#include "decode.h"

#include <zlib.h>

static bool validate_png(Buffer input, const uint8_t **separate_frame);
static int load_frame(Buffer input, const uint8_t *control, VipsImage **image);
static void write_u32(uint8_t *p, uint32_t value);

int load_png(Buffer input, const MediaOptions *options, VipsImage **image) {
    const uint8_t *separate_frame = NULL;
    if (!validate_png(input, &separate_frame))
        return MEDIA_INVALID_IMAGE;

    int status = check_dimensions(be32(input.data + 16), be32(input.data + 20), options);
    if (status != MEDIA_OK)
        return status;

    // Usually the default PNG image is also the first animation frame.
    // Only APNGs with a separate poster need a different compressed stream.
    if (separate_frame)
        return load_frame(input, separate_frame, image);

    if (vips_pngload_buffer((void *)input.data, input.length, image,
                            "access", VIPS_ACCESS_SEQUENTIAL, "fail_on", VIPS_FAIL_ON_WARNING, NULL))
        return MEDIA_INVALID_IMAGE;

    return MEDIA_OK;
}

static bool validate_png(Buffer input, const uint8_t **separate_frame) {
    if (input.length < 33 || memcmp(input.data, "\x89PNG\r\n\x1a\n", 8))
        return false;

    uint32_t width = be32(input.data + 16), height = be32(input.data + 20);
    uint32_t frames = 0, expected = 0, sequence = 0;
    bool idat_frame = false, needs_data = false;
    enum { START, HEADER, PALETTE, DATA, AFTER_DATA } section = START;
    size_t offset = 8;
    while (input.length - offset >= 12) {
        size_t size = be32(input.data + offset);
        const uint8_t *kind = input.data + offset + 4;
        const uint8_t *data = kind + 4;
        if (size > input.length - offset - 12 || crc32_z(0, kind, size + 4) != be32(data + size))
            return false;

        offset += size + 12;
        for (int i = 0; i < 4; i++) {
            if (!g_ascii_isalpha(kind[i]))
                return false;
        }
        if (!g_ascii_isupper(kind[2]))
            return false;

        if (section == START) {
            if (memcmp(kind, "IHDR", 4) || size != 13)
                return false;
            section = HEADER;
        } else if (!memcmp(kind, "PLTE", 4)) {
            if (section != HEADER || !size || size > 768 || size % 3)
                return false;
            section = PALETTE;
        } else if (!memcmp(kind, "IDAT", 4)) {
            if (section == AFTER_DATA)
                return false;

            // Empty IDAT chunks are legal, but the complete run must carry
            // pixels even when it is only an APNG poster.
            if (section != DATA || size)
                needs_data = !size;
            section = DATA;
        } else if (!memcmp(kind, "IEND", 4)) {
            return section >= DATA && !size && offset == input.length &&
                frames == expected && !needs_data;
        } else if (g_ascii_isupper(kind[0])) {
            return false; // Unknown or repeated critical chunk.
        } else if (section == DATA) {
            section = AFTER_DATA;
        }

        if (!memcmp(kind, "acTL", 4)) {
            if (section >= DATA || expected || size != 8 || !be32(data))
                return false;

            expected = be32(data);
        } else if (!memcmp(kind, "fcTL", 4)) {
            if (size != 26 || frames >= expected || needs_data || be32(data) != sequence++)
                return false;

            uint32_t w = be32(data + 4), h = be32(data + 8);
            if (!w || !h || w > width || h > height || be32(data + 12) > width - w ||
                be32(data + 16) > height - h || data[24] > 2 || data[25] > 1)
                return false;

            idat_frame = section < DATA;
            if (idat_frame && (w != width || h != height))
                return false;
            if (!frames && !idat_frame)
                *separate_frame = data;

            frames++;
            needs_data = true;
        } else if (!memcmp(kind, "fdAT", 4)) {
            if (size < 4 || !frames || idat_frame || be32(data) != sequence++)
                return false;

            if (size > 4)
                needs_data = false;
        }
    }

    return false;
}

// libpng only reads IDAT. Reframe the selected fdAT payloads without
// decompressing them, retaining the palette, transparency and color profile.
static int load_frame(Buffer input, const uint8_t *control, VipsImage **image) {
    g_autofree uint8_t *png = g_try_malloc(input.length);
    if (!png)
        return MEDIA_FAILED;

    memcpy(png, input.data, 33);
    memcpy(png + 16, control + 4, 8); // Frame dimensions replace canvas dimensions.
    write_u32(png + 29, crc32_z(0, png + 12, 17));
    size_t length = 33;
    for (size_t offset = 33; offset < input.length - 12;) {
        const uint8_t *chunk = input.data + offset;
        const uint8_t *kind = chunk + 4;
        size_t size = be32(chunk);
        offset += size + 12;

        if (!memcmp(kind, "fcTL", 4)) {
            if (kind + 4 != control)
                break;
        } else if (!memcmp(kind, "fdAT", 4)) {
            // Drop the sequence number and recalculate the IDAT checksum.
            write_u32(png + length, size - 4);
            memcpy(png + length + 4, "IDAT", 4);
            memcpy(png + length + 8, chunk + 12, size - 4);
            write_u32(png + length + 4 + size, crc32_z(0, png + length + 4, size));
            length += size + 8;
        } else if (chunk < control && memcmp(kind, "acTL", 4) && memcmp(kind, "IDAT", 4)) {
            memcpy(png + length, chunk, size + 12);
            length += size + 12;
        }
    }

    memcpy(png + length, input.data + input.length - 12, 12);

    g_autoptr(VipsImage) frame = NULL;
    if (vips_pngload_buffer(png, length + 12, &frame, "access", VIPS_ACCESS_SEQUENTIAL,
                            "fail_on", VIPS_FAIL_ON_WARNING, NULL))
        return MEDIA_INVALID_IMAGE;

    g_object_set_data_full(G_OBJECT(frame), "compressed-frame", g_steal_pointer(&png), g_free);

    // The first frame is drawn on transparent black, never over the poster.
    g_autoptr(VipsImage) alpha = NULL;
    if (!vips_image_hasalpha(frame) && vips_addalpha(frame, &alpha, NULL))
        return MEDIA_FAILED;
    if (vips_embed(alpha ? alpha : frame, image, be32(control + 12), be32(control + 16),
                   be32(input.data + 16), be32(input.data + 20), NULL))
        return MEDIA_FAILED;

    return MEDIA_OK;
}

static void write_u32(uint8_t *p, uint32_t value) {
    uint32_t n = GUINT32_TO_BE(value);
    memcpy(p, &n, sizeof(n));
}
