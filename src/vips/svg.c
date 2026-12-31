// Validate a static, self-contained SVG before handing the same bytes to
// libvips. Rasterize at the fitted size, not at the intrinsic size first.
#include "decode.h"

#include <libxml/xmlreader.h>
#include <math.h>

#define SVG_NAMESPACE "http://www.w3.org/2000/svg"
#define XLINK_NAMESPACE "http://www.w3.org/1999/xlink"
#define MAX_SVG_NODES 100000
#define MAX_SVG_SCALE 100000.0 // Upper bound of libvips' svgload scale property.

G_DEFINE_AUTOPTR_CLEANUP_FUNC(xmlTextReader, xmlFreeTextReader)
G_DEFINE_AUTOPTR_CLEANUP_FUNC(xmlChar, xmlFree)

typedef struct {
    double width, height;
} SvgSize;

static bool validate_svg(Buffer input, SvgSize *size);
static bool intrinsic_size(xmlTextReader *reader, SvgSize *size);
static double dimension(xmlChar *attribute);
static bool allowed_element(xmlTextReader *reader);
static bool local_attribute(xmlTextReader *reader);

int render_svg(Buffer input, const MediaOptions *options, VipsImage **image) {
    SvgSize size;
    if ((!options->width && !options->height) || !validate_svg(input, &size))
        return MEDIA_INVALID_IMAGE;

    // Round up for admission, but keep fractional dimensions for fitting.
    if (size.width > options->max_input_dimension || size.height > options->max_input_dimension)
        return MEDIA_LIMIT_EXCEEDED;

    int status = check_dimensions(ceil(size.width), ceil(size.height), options);
    if (status != MEDIA_OK)
        return status;

    double x = options->width ? options->width / size.width : INFINITY;
    double y = options->height ? options->height / size.height : INFINITY;
    // libvips rounds up. Avoid a spurious extra pixel from e.g. (25 / 11) * 11.
    double scale = nextafter(MIN(x, y), 0.0);
    if (scale > MAX_SVG_SCALE || size.width * scale > options->max_output_dimension ||
        size.height * scale > options->max_output_dimension)
        return MEDIA_LIMIT_EXCEEDED;

    // The memory loader borrows input, supplies no base URI to librsvg and
    // generates sRGB tiles lazily as the output encoder requests them.
    if (vips_svgload_buffer((void *)input.data, input.length, image,
                            "scale", scale, "dpi", 96.0, "unlimited", FALSE,
                            "access", VIPS_ACCESS_SEQUENTIAL, "fail_on", VIPS_FAIL_ON_WARNING, NULL))
        return MEDIA_INVALID_IMAGE;

    return MEDIA_OK;
}

static bool validate_svg(Buffer input, SvgSize *size) {
    const char *xml = (const char *)input.data;
    if (!g_utf8_validate(xml, input.length, NULL) || g_strstr_len(xml, input.length, "<!DOCTYPE"))
        return false;

    int flags = XML_PARSE_NO_XXE | XML_PARSE_NONET | XML_PARSE_NOERROR | XML_PARSE_NOWARNING;
    g_autoptr(xmlTextReader) reader = xmlReaderForMemory(xml, input.length, NULL, NULL, flags);
    if (!reader)
        return false;

    int nodes = 0, result;
    bool root = false;
    while ((result = xmlTextReaderRead(reader)) == 1) {
        int type = xmlTextReaderNodeType(reader);
        if (++nodes > MAX_SVG_NODES || type == XML_READER_TYPE_DOCUMENT_TYPE ||
            type == XML_READER_TYPE_PROCESSING_INSTRUCTION || type == XML_READER_TYPE_ENTITY_REFERENCE)
            return false;
        if (type != XML_READER_TYPE_ELEMENT)
            continue;

        if (!root) {
            // Both parsers must interpret these exact bytes the same way.
            const char *encoding = (const char *)xmlTextReaderConstEncoding(reader);
            if ((encoding && g_ascii_strcasecmp(encoding, "UTF-8")) ||
                !xmlStrEqual(xmlTextReaderConstLocalName(reader), BAD_CAST "svg") ||
                !intrinsic_size(reader, size))
                return false;

            root = true;
        }

        if (!allowed_element(reader))
            return false;
    }

    return root && result == 0;
}

static bool intrinsic_size(xmlTextReader *reader, SvgSize *size) {
    g_autoptr(xmlChar) width = xmlTextReaderGetAttribute(reader, BAD_CAST "width");
    g_autoptr(xmlChar) height = xmlTextReaderGetAttribute(reader, BAD_CAST "height");
    g_autoptr(xmlChar) view = xmlTextReaderGetAttribute(reader, BAD_CAST "viewBox");
    double w = dimension(width), h = dimension(height);
    if (view) {
        double box[4];
        char *p = (char *)view;
        for (int i = 0; i < 4; i++) {
            p += strspn(p, " \t\r\n,");
            char *end;
            box[i] = g_ascii_strtod(p, &end);
            if (end == p || !isfinite(box[i]))
                return false;

            p = end;
        }
        if (p[strspn(p, " \t\r\n")] || box[2] <= 0 || box[3] <= 0)
            return false;

        // With one explicit axis, libvips derives the other from the aspect ratio.
        if (!w && !h) {
            w = box[2];
            h = box[3];
        } else if (!w) {
            w = h * box[2] / box[3];
        } else if (!h) {
            h = w * box[3] / box[2];
        }
    }

    *size = (SvgSize){w, h};

    return isfinite(w) && isfinite(h) && w > 0 && h > 0;
}

// Zero means the axis must be inferred from the viewBox, not an explicit 0px.
static double dimension(xmlChar *attribute) {
    if (!attribute || !strcmp(g_strstrip((char *)attribute), "100%"))
        return 0;

    char *end;
    double pixels = g_ascii_strtod((char *)attribute, &end);

    return pixels > 0 && (!*end || !strcmp(end, "px")) ? pixels : NAN;
}

static bool allowed_element(xmlTextReader *reader) {
    static const char *const elements[] = {
        "svg", "g", "defs", "title", "desc", "path", "rect", "circle", "ellipse", "line",
        "polyline", "polygon", "symbol", "use", "linearGradient", "radialGradient", "stop",
        "clipPath", "mask", "pattern", "marker", NULL,
    };
    const char *name = (const char *)xmlTextReaderConstLocalName(reader);
    const char *ns = (const char *)xmlTextReaderConstNamespaceUri(reader);
    if ((ns && strcmp(ns, SVG_NAMESPACE)) || !g_strv_contains(elements, name))
        return false;

    int attr = xmlTextReaderMoveToFirstAttribute(reader);
    while (attr == 1) {
        if (!xmlTextReaderIsNamespaceDecl(reader) && !local_attribute(reader))
            return false;

        attr = xmlTextReaderMoveToNextAttribute(reader);
    }
    xmlTextReaderMoveToElement(reader);

    return attr == 0;
}

static bool local_attribute(xmlTextReader *reader) {
    const char *ns = (const char *)xmlTextReaderConstNamespaceUri(reader);
    const char *name = (const char *)xmlTextReaderConstLocalName(reader);
    const char *value = (const char *)xmlTextReaderConstValue(reader);
    if (!value || (ns && strcmp(ns, XLINK_NAMESPACE)) || !g_ascii_strncasecmp(name, "on", 2) ||
        !g_ascii_strcasecmp(name, "base") || !g_ascii_strcasecmp(name, "src"))
        return false;

    // Permit local paint servers such as url(#gradient), but not CSS escapes,
    // imports, comments, animations, or references to another document.
    g_autofree char *lower = g_ascii_strdown(value, -1);
    if ((!g_ascii_strcasecmp(name, "href") && g_strstrip(lower)[0] != '#') ||
        strpbrk(lower, "\\@") || strstr(lower, "/*") ||
        strstr(lower, "animation") || strstr(lower, "transition"))
        return false;

    const char *p = lower;
    while ((p = strstr(p, "url"))) {
        p += 3;
        p += strspn(p, " \t\r\n");
        if (!g_str_has_prefix(p, "(#"))
            return false;
    }

    return true;
}
