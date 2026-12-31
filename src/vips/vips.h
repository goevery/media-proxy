#ifndef MEDIA_VIPS_H
#define MEDIA_VIPS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

enum {
    MEDIA_OK = 0,
    MEDIA_INVALID_IMAGE = 1,
    MEDIA_LIMIT_EXCEEDED = 2,
    MEDIA_FAILED = 3,
    MEDIA_UNSUPPORTED_FORMAT = 4,
};

enum {
    MEDIA_JPEG = 1,
    MEDIA_PNG = 2,
    MEDIA_WEBP = 3,
    MEDIA_AVIF = 4,
    MEDIA_HEIC = 5,
    MEDIA_GIF = 6,
    MEDIA_TIFF = 7,
    MEDIA_JXL = 8,
    MEDIA_SVG = 9,
};

typedef struct {
    int format;
    uint32_t width;  // Zero means no requested bound on this axis.
    uint32_t height;
    uint32_t max_input_dimension;
    uint64_t max_input_pixels;
    uint32_t max_output_dimension;
} MediaOptions;

// Writes are synchronous and serialized. Return false to abort the encode.
typedef struct {
    void *context;
    bool (*write)(void *context, const uint8_t *data, size_t length);
    int input_format;
    uint32_t width;
    uint32_t height;
} MediaOutput;

int media_init(void);

// All arguments, including the compressed input, are borrowed for this call only.
int media_transform(const uint8_t *data, size_t length,
                    const MediaOptions *options, MediaOutput *output);

#endif
