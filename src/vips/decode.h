#ifndef MEDIA_DECODE_H
#define MEDIA_DECODE_H

#include "vips.h"

#include <limits.h>
#include <string.h>
#include <vips/vips.h>

// Borrowed, possibly unaligned, compressed input or a slice of it.
typedef struct {
    const uint8_t *data;
    size_t length;
} Buffer;

int decode(Buffer input, const MediaOptions *options, VipsImage **image, int *format);
int check_dimensions(uint32_t width, uint32_t height, const MediaOptions *options);
int load_png(Buffer input, const MediaOptions *options, VipsImage **image);
int load_heif(Buffer input, const MediaOptions *options, VipsImage **image, int *format);
int render_svg(Buffer input, const MediaOptions *options, VipsImage **image);

bool valid_jpeg(Buffer input);
bool valid_webp(Buffer input);
bool valid_gif(Buffer input);

// Read fields only after checking the enclosing record's length.
static inline uint16_t le16(const uint8_t *p) {
    uint16_t n;
    memcpy(&n, p, sizeof(n));

    return GUINT16_FROM_LE(n);
}

static inline uint32_t le32(const uint8_t *p) {
    uint32_t n;
    memcpy(&n, p, sizeof(n));

    return GUINT32_FROM_LE(n);
}

static inline uint16_t be16(const uint8_t *p) {
    uint16_t n;
    memcpy(&n, p, sizeof(n));

    return GUINT16_FROM_BE(n);
}

static inline uint32_t be32(const uint8_t *p) {
    uint32_t n;
    memcpy(&n, p, sizeof(n));

    return GUINT32_FROM_BE(n);
}

#endif
