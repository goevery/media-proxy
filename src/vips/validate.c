// Check framing the pixel decoders can ignore, including trailing data
// after a valid first frame. Variable-sized records advance a bounded slice.
#include "decode.h"

#include <webp/decode.h>

static bool skip(Buffer *input, size_t count);
static bool webp_chunk(Buffer *input, const uint8_t **kind, Buffer *payload);
static bool webp_frame(Buffer frame);

bool valid_jpeg(Buffer input) {
    if (input.length < 2 || memcmp(input.data, "\xff\xd8", 2))
        return false;

    // Skip length-delimited segments: EXIF can contain a complete thumbnail.
    skip(&input, 2);
    while (input.length) {
        const uint8_t *marker = memchr(input.data, 0xff, input.length);
        if (!marker)
            return false;

        skip(&input, marker - input.data);
        while (input.length && input.data[0] == 0xff)
            skip(&input, 1);
        if (!input.length)
            return false;

        uint8_t code = input.data[0];
        skip(&input, 1);
        if (code == 0xd9)
            return !input.length;
        if (code <= 1 || (code >= 0xd0 && code <= 0xd7))
            continue; // Stuffed data, TEM or restart.
        if (code == 0xd8 || input.length < 2)
            return false;

        size_t length = be16(input.data);
        if (length < 2 || !skip(&input, length))
            return false;
    }

    return false;
}

bool valid_webp(Buffer input) {
    enum { ICC = 0x20, ALPHA = 0x10, EXIF = 0x08, XMP = 0x04, ANIMATION = 0x02 };
    if (input.length < 12 || memcmp(input.data, "RIFF", 4) ||
        le32(input.data + 4) != input.length - 8 || memcmp(input.data + 8, "WEBP", 4))
        return false;

    skip(&input, 12);
    const uint8_t *kind;
    Buffer payload;
    if (!webp_chunk(&input, &kind, &payload))
        return false;
    if (!memcmp(kind, "VP8 ", 4) || !memcmp(kind, "VP8L", 4))
        return !input.length;
    if (memcmp(kind, "VP8X", 4) || payload.length != 10)
        return false;

    uint8_t flags = payload.data[0];
    uint8_t features = 0;
    bool image = false;
    while (input.length) {
        if (!webp_chunk(&input, &kind, &payload))
            return false;

        bool before_pixels = !image && !(features & (ALPHA | ANIMATION));
        if (!memcmp(kind, "VP8X", 4)) {
            return false;
        } else if (!memcmp(kind, "ICCP", 4)) {
            if (!before_pixels || (features & ICC))
                return false;
            features |= ICC;
        } else if (!memcmp(kind, "EXIF", 4)) {
            features |= EXIF;
        } else if (!memcmp(kind, "XMP ", 4)) {
            features |= XMP;
        } else if (!memcmp(kind, "ANIM", 4)) {
            if (!before_pixels || !(flags & ANIMATION) || payload.length != 6)
                return false;

            // Alpha can be present in any frame, not just the first.
            features |= ANIMATION | (flags & ALPHA);
        } else if (!memcmp(kind, "ANMF", 4)) {
            if (!(features & ANIMATION) || !webp_frame(payload))
                return false;
            image = true;
        } else if (!memcmp(kind, "ALPH", 4)) {
            if (!before_pixels)
                return false;
            features |= ALPHA;
        } else if (!memcmp(kind, "VP8 ", 4)) {
            if (image || (features & ANIMATION))
                return false;
            image = true;
        } else if (!memcmp(kind, "VP8L", 4)) {
            if (!before_pixels || payload.length < 5)
                return false;

            // VP8L has its own alpha. A missing VP8X flag can lose that channel.
            features |= (payload.data[4] | flags) & ALPHA;
            image = true;
        }
    }

    return image && features == (flags & (ICC | ALPHA | EXIF | XMP | ANIMATION));
}

bool valid_gif(Buffer input) {
    if (input.length < 13 || (memcmp(input.data, "GIF87a", 6) && memcmp(input.data, "GIF89a", 6)))
        return false;

    uint32_t width = le16(input.data + 6), height = le16(input.data + 8);
    uint8_t packed = input.data[10];
    skip(&input, 13);
    if ((packed & 0x80) && !skip(&input, 6u << (packed & 7)))
        return false;

    bool image = false;
    while (input.length) {
        uint8_t block = input.data[0];
        if (block == 0x3b)
            return image && input.length == 1;

        if (block == 0x2c) {
            if (input.length < 10)
                return false;

            const uint8_t *frame = input.data + 1;
            uint32_t w = le16(frame + 4), h = le16(frame + 6);
            if (!w || !h || le16(frame) + w > width || le16(frame + 2) + h > height)
                return false;

            image = true;
            packed = frame[8];
            skip(&input, 10);
            if ((packed & 0x80) && !skip(&input, 6u << (packed & 7)))
                return false;
            if (input.length < 2 || input.data[0] < 2 || input.data[0] > 8 || !input.data[1])
                return false;
            skip(&input, 1); // LZW code size.
        } else if (block != 0x21 || !skip(&input, 2)) {
            return false;
        }

        // Both image data and extensions use zero-terminated sub-blocks.
        uint8_t size;
        do {
            if (!input.length)
                return false;
            size = input.data[0];
            if (!skip(&input, 1u + size))
                return false;
        } while (size);
    }

    return false;
}

static bool skip(Buffer *input, size_t count) {
    if (count > input->length)
        return false;

    input->data += count;
    input->length -= count;

    return true;
}

static bool webp_chunk(Buffer *input, const uint8_t **kind, Buffer *payload) {
    if (input->length < 8)
        return false;

    *kind = input->data;
    size_t size = le32(input->data + 4);
    skip(input, 8);
    *payload = (Buffer){input->data, size};
    if (!skip(input, size))
        return false;

    // Odd-sized chunks have one zero pad byte outside the declared payload.
    return !(size & 1) || (input->length && !input->data[0] && skip(input, 1));
}

// The demuxer checks frame placement against the canvas, but uses the
// bitstream dimensions even when they disagree with the ANMF rectangle.
static bool webp_frame(Buffer frame) {
    const uint8_t *rect = frame.data;
    const uint8_t *kind;
    Buffer payload;
    if (!skip(&frame, 16) || !webp_chunk(&frame, &kind, &payload))
        return false;

    if (!memcmp(kind, "ALPH", 4)) {
        if (!webp_chunk(&frame, &kind, &payload) || memcmp(kind, "VP8 ", 4))
            return false;
    } else if (memcmp(kind, "VP8 ", 4) && memcmp(kind, "VP8L", 4)) {
        return false;
    }

    WebPBitstreamFeatures pixels;
    return !frame.length && WebPGetFeatures(kind, payload.length + 8, &pixels) == VP8_STATUS_OK &&
        (uint32_t)pixels.width == 1 + (le32(rect + 6) & 0xffffff) &&
        (uint32_t)pixels.height == 1 + (le32(rect + 9) & 0xffffff);
}
