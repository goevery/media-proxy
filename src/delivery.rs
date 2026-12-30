//! Canonical Delivery path parsing and validation.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

/// Applies to both requested bounds and resulting image dimensions.
pub(crate) const MAX_OUTPUT_DIMENSION: u32 = 8_192;

pub(crate) struct DeliveryRequest<'a> {
    pub(crate) alias: &'a str,
    pub(crate) object: String,
    /// `None` requests Raw delivery.
    pub(crate) transformation: Option<ImageTransformation>,
    pub(crate) disposition: Option<Disposition>,
    pub(crate) filename: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ImageTransformation {
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) format: ImageFormat,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImageFormat {
    Jpeg,
    Png,
    Webp,
    Avif,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    Inline,
    Attachment,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    NotDelivery,
    InvalidPath,
    Unacceptable,
}

impl<'a> DeliveryRequest<'a> {
    /// Parse the original URI path, without percent-decoding or normalizing it.
    pub(crate) fn parse(path: &'a str) -> Result<Self, ParseError> {
        use ParseError::{InvalidPath, NotDelivery};

        let mut parts = path.strip_prefix('/').ok_or(NotDelivery)?.split('/');
        let (Some(alias), Some(object), Some(kind @ ("raw" | "image"))) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(NotDelivery);
        };

        let options = parts.next();
        if parts.next().is_some() || !valid_alias(alias) {
            return Err(InvalidPath);
        }

        let object = decode_name(object)?;

        // Consume each allowed key once, in wire order. Anything left over is
        // empty, unknown, duplicated, out of order, or inapplicable to Raw.
        let mut pairs = options.into_iter().flat_map(|s| s.split(',')).peekable();
        let mut take = |prefix: &str| {
            let value = pairs.peek()?.strip_prefix(prefix)?;
            pairs.next();

            Some(value)
        };

        let transformation = if kind == "image" {
            let width = take("width:").map(dimension).transpose()?;
            let height = take("height:").map(dimension).transpose()?;
            let format = match take("format:") {
                Some("jpeg") => ImageFormat::Jpeg,
                Some("png") => ImageFormat::Png,
                Some("webp") => ImageFormat::Webp,
                Some("avif") => ImageFormat::Avif,
                _ => return Err(InvalidPath),
            };

            Some(ImageTransformation {
                width,
                height,
                format,
            })
        } else {
            None
        };

        let disposition = match take("disposition:") {
            None => None,
            Some("inline") => Some(Disposition::Inline),
            Some("attachment") => Some(Disposition::Attachment),
            _ => return Err(InvalidPath),
        };

        let filename = take("filename:").map(decode_name).transpose()?;

        if pairs.next().is_some() {
            return Err(InvalidPath);
        }

        if let Some(name) = &filename {
            validate_filename(name, transformation.as_ref())?;
        }

        Ok(Self {
            alias,
            object,
            transformation,
            disposition,
            filename,
        })
    }

    pub(crate) fn is_raw(&self) -> bool {
        self.transformation.is_none()
    }
}

pub(crate) fn valid_alias(alias: &str) -> bool {
    alias.len() <= 63
        && alias.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_filename(name: &str) -> bool {
    !matches!(name.trim(), "" | "." | "..")
        && !name.contains(['/', '\\'])
        && !name.contains(char::is_control)
}

fn decode_name(encoded: &str) -> Result<String, ParseError> {
    if encoded.is_empty() {
        return Err(ParseError::InvalidPath);
    }

    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| ParseError::InvalidPath)?;

    String::from_utf8(bytes).map_err(|_| ParseError::InvalidPath)
}

fn dimension(value: &str) -> Result<u32, ParseError> {
    if value.is_empty() || value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::InvalidPath);
    }

    value
        .parse()
        .ok()
        .filter(|&n| n <= MAX_OUTPUT_DIMENSION)
        .ok_or(ParseError::Unacceptable)
}

fn validate_filename(name: &str, image: Option<&ImageTransformation>) -> Result<(), ParseError> {
    if !valid_filename(name) {
        return Err(ParseError::InvalidPath);
    }

    if let (Some(image), Some((_, extension))) = (image, name.rsplit_once('.')) {
        let matches = match image.format {
            ImageFormat::Jpeg => {
                extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg")
            }
            ImageFormat::Png => extension.eq_ignore_ascii_case("png"),
            ImageFormat::Webp => extension.eq_ignore_ascii_case("webp"),
            ImageFormat::Avif => extension.eq_ignore_ascii_case("avif"),
        };

        if !matches {
            return Err(ParseError::Unacceptable);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ParseError::{InvalidPath, Unacceptable};

    #[test]
    fn raw_preserves_object_identity_and_omitted_options() {
        let raw = DeliveryRequest::parse("/photos/dXNlcnMvMTIzLmpwZw/raw").unwrap();

        assert_eq!(raw.alias, "photos");
        assert_eq!(raw.object, "users/123.jpg");
        assert!(raw.is_raw());
        assert_eq!(raw.disposition, None);
        assert_eq!(raw.filename, None);

        for name in [
            "a//b/../c",
            "/a%2Fb?#,:=",
            "café.jpg",
            "cafe\u{301}.jpg",
            "📷/東京",
        ] {
            let path = format!("/a/{}/raw", URL_SAFE_NO_PAD.encode(name));

            assert_eq!(DeliveryRequest::parse(&path).unwrap().object, name);
        }
    }

    #[test]
    fn parses_raw_presentation_independently_of_the_object_name() {
        let raw = DeliveryRequest::parse(
            "/invoices/MjAyNi9xMS5wZGY/raw/disposition:attachment,filename:cmVwb3J0IDIwMjYucGRm",
        )
        .unwrap();

        assert!(raw.is_raw());
        assert_eq!(raw.object, "2026/q1.pdf");
        assert_eq!(raw.disposition, Some(Disposition::Attachment));
        assert_eq!(raw.filename.as_deref(), Some("report 2026.pdf"));

        let named = DeliveryRequest::parse("/a/YQ/raw/filename:Yg").unwrap();

        assert_eq!(named.filename.as_deref(), Some("b"));
        assert_eq!(named.disposition, None);
    }

    #[test]
    fn parses_all_formats_and_optional_bounds() {
        for (options, width, height, format) in [
            ("format:jpeg", None, None, ImageFormat::Jpeg),
            ("width:1,format:png", Some(1), None, ImageFormat::Png),
            (
                "height:8192,format:avif",
                None,
                Some(8192),
                ImageFormat::Avif,
            ),
            (
                "width:320,height:240,format:webp",
                Some(320),
                Some(240),
                ImageFormat::Webp,
            ),
        ] {
            let path = format!("/photos/dXNlcnMvMTIzLmpwZw/image/{options}");
            let request = DeliveryRequest::parse(&path).unwrap();

            assert!(!request.is_raw());
            assert_eq!(
                request.transformation,
                Some(ImageTransformation {
                    width,
                    height,
                    format
                })
            );
        }
    }

    #[test]
    fn accepts_a_complete_international_filename_and_jpeg_extension() {
        let name = "東京 2026.JPG";
        let path = format!(
            "/a/YQ/image/width:1,height:2,format:jpeg,disposition:inline,filename:{}",
            URL_SAFE_NO_PAD.encode(name)
        );
        let request = DeliveryRequest::parse(&path).unwrap();

        assert_eq!(request.disposition, Some(Disposition::Inline));
        assert_eq!(request.filename.as_deref(), Some(name));
    }

    #[test]
    fn bucket_alias_is_one_to_sixty_three_ascii_bytes() {
        for alias in ["a", "a-1", "z-", &"a".repeat(63)] {
            assert!(DeliveryRequest::parse(&format!("/{alias}/YQ/raw")).is_ok());
        }

        for alias in [
            "",
            "A",
            "-a",
            "1a",
            "a.b",
            "a_b",
            "é",
            "%61",
            &"a".repeat(64),
        ] {
            assert_eq!(
                DeliveryRequest::parse(&format!("/{alias}/YQ/raw")).err(),
                Some(InvalidPath)
            );
        }
    }

    #[test]
    fn names_require_canonical_unpadded_base64url_and_utf8() {
        // YR has nonzero unused bits; _w decodes to invalid UTF-8.
        for token in ["", "YQ=", "YQ==", "Y", "YR", "_w", "YQ%3D", "YQ+Z", "Y Q"] {
            for path in [
                format!("/a/{token}/raw"),
                format!("/a/YQ/raw/filename:{token}"),
            ] {
                assert_eq!(DeliveryRequest::parse(&path).err(), Some(InvalidPath));
            }
        }
    }

    #[test]
    fn rejects_ambiguous_unknown_or_inapplicable_options() {
        for suffix in [
            "raw/",
            "raw/format:jpeg",
            "raw/width:1",
            "raw/height:1",
            "raw/disposition:auto",
            "raw/disposition:Inline",
            "raw/filename:YQ,disposition:inline",
            "raw/disposition:inline,disposition:inline",
            "raw/filename:YQ,filename:Yg",
            "raw/disposition=attachment",
            "raw/filename=YQ",
            "image",
            "image/",
            "image/width:1",
            "image/format:jpg",
            "image/format:JPEG",
            "image/format:gif",
            "image/Format:jpeg",
            "image/format%3Ajpeg",
            "image/format=jpeg",
            "image/width=1,format:jpeg",
            "image/height=2,format:jpeg",
            "image/width:1,format=jpeg",
            "image/format::jpeg",
            "image/width:1, format:jpeg",
            "image/format:jpeg/",
            "image/format:jpeg,",
            "image/,format:jpeg",
            "image/width:1,,format:jpeg",
            "image/format:jpeg,quality:80",
            "image/width:1,width:2,format:jpeg",
            "image/height:1,width:2,format:png",
            "image/format:png,height:1",
            "image/format:png,format:jpeg",
            "image/format:png,disposition:",
        ] {
            assert_eq!(
                DeliveryRequest::parse(&format!("/a/YQ/{suffix}")).err(),
                Some(InvalidPath),
                "{suffix}"
            );
        }
    }

    #[test]
    fn distinguishes_malformed_dimensions_from_excessive_bounds() {
        for key in ["width", "height"] {
            for n in ["", "0", "01", "+1", "-1", " 1", "1.0", "1e3", "１"] {
                let path = format!("/a/YQ/image/{key}:{n},format:jpeg");

                assert_eq!(DeliveryRequest::parse(&path).err(), Some(InvalidPath));
            }

            for n in ["8193", "4294967296", "9999999999999999999999999"] {
                let path = format!("/a/YQ/image/{key}:{n},format:jpeg");

                assert_eq!(DeliveryRequest::parse(&path).err(), Some(Unacceptable));
            }
        }
    }

    #[test]
    fn custom_filenames_cannot_supply_paths_headers_or_a_conflicting_extension() {
        for name in [
            ".",
            "..",
            " ",
            "../a",
            "a\\b",
            "a\0b",
            "a\r\nX-Test: b",
            "a\u{7f}",
        ] {
            let path = format!("/a/YQ/raw/filename:{}", URL_SAFE_NO_PAD.encode(name));

            assert_eq!(DeliveryRequest::parse(&path).err(), Some(InvalidPath));
        }

        let path = "/a/YQ/image/format:webp,filename:cGhvdG8uanBn";

        assert_eq!(DeliveryRequest::parse(path).err(), Some(Unacceptable));
    }
}
