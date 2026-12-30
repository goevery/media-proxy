#ifndef MEDIA_VIPS_H
#define MEDIA_VIPS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// Writes are synchronous and serialized. Return false to abort the encode.
// Neither the input nor this destination is retained after the call.
typedef struct {
    void *context;
    bool (*write)(void *context, const uint8_t *data, size_t length);
    uint32_t width;
    uint32_t height;
} MediaOutput;

enum {
    MEDIA_OK = 0,
    MEDIA_INVALID_IMAGE = 1,
    MEDIA_LIMIT_EXCEEDED = 2,
    MEDIA_FAILED = 3,
};

int media_init(void);
int media_jpeg_to_webp(const uint8_t *input, size_t length,
                       uint32_t max_width, uint32_t max_height,
                       uint32_t max_input_dimension, uint64_t max_input_pixels,
                       uint32_t max_output_dimension, MediaOutput *output);

#endif
