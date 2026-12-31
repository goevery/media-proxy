//! Image Transformation options shared by path parsing, processing and presentation.

/// Applies to both requested bounds and resulting image dimensions.
pub(crate) const MAX_OUTPUT_DIMENSION: u32 = 8_192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImageTransformation {
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) format: ImageFormat,
}

/// Format identified by the decoder, independent of the requested encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum InputFormat {
    Jpeg,
    Png,
    Webp,
    Avif,
    Heic,
    Gif,
    Tiff,
    Jxl,
    Svg,
}

// Encoder tags shared with vips.h.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub(crate) enum ImageFormat {
    Jpeg = 1,
    Png = 2,
    Webp = 3,
    Avif = 4,
}

impl ImageFormat {
    pub(crate) fn content_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
        }
    }

    pub(crate) fn accepts_extension(self, extension: &str) -> bool {
        extension.eq_ignore_ascii_case(self.extension())
            || (self == Self::Jpeg && extension.eq_ignore_ascii_case("jpeg"))
    }
}
