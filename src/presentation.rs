//! Response headers derived from the Representation and requested Delivery, not GCS metadata.

use crate::delivery::{DeliveryRequest, Disposition, valid_filename};
use crate::transformation::ImageFormat;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

pub(crate) const PREFIX_BYTES: usize = 4096;

pub(crate) struct Presentation {
    pub(crate) content_type: &'static str,
    pub(crate) content_disposition: String,
}

/// `None` means the requested inline presentation is not allowed.
pub(crate) fn raw(request: &DeliveryRequest<'_>, prefix: &[u8]) -> Option<Presentation> {
    let kind = infer::get(prefix);
    let content_type = kind.map_or("application/octet-stream", |kind| kind.mime_type());
    let inline = matches!(
        content_type,
        "image/jpeg"
            | "image/png"
            | "image/webp"
            | "image/avif"
            | "image/gif"
            | "video/mp4"
            | "video/webm"
            | "video/quicktime"
            | "audio/mpeg"
            | "audio/m4a"
            | "audio/aac"
            | "audio/ogg"
            | "audio/opus"
            | "audio/x-wav"
            | "audio/x-flac"
            | "application/pdf"
    );
    if !inline && request.disposition == Some(Disposition::Inline) {
        return None;
    }

    let filename = filename(request, kind.map(|kind| kind.extension()));

    Some(Presentation {
        content_type,
        content_disposition: content_disposition(request, inline, &filename),
    })
}

pub(crate) fn image(request: &DeliveryRequest<'_>, format: ImageFormat) -> Presentation {
    let filename = filename(request, Some(format.extension()));

    Presentation {
        content_type: format.content_type(),
        content_disposition: content_disposition(request, true, &filename),
    }
}

fn filename(request: &DeliveryRequest<'_>, extension: Option<&str>) -> String {
    let name = request.filename.as_deref().unwrap_or_else(|| {
        request
            .object
            .rsplit('/')
            .next()
            .filter(|name| valid_filename(name))
            .unwrap_or("file")
    });
    let Some(extension) = extension else {
        return name.to_owned();
    };

    // Only replace an existing extension on a name derived for a transformation.
    let stem = match name.rsplit_once('.') {
        Some(_) if request.is_raw() || request.filename.is_some() => return name.to_owned(),
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };

    format!("{stem}.{extension}")
}

fn content_disposition(request: &DeliveryRequest<'_>, inline: bool, filename: &str) -> String {
    let disposition = if inline && request.disposition != Some(Disposition::Attachment) {
        "inline"
    } else {
        "attachment"
    };

    // Keep a quoted ASCII fallback for older clients and preserve the original
    // UTF-8 name via RFC 8187 when the fallback would be lossy.
    let fallback = filename.replace(
        |c: char| !c.is_ascii() || matches!(c, '"' | '%' | '\\'),
        "_",
    );
    let mut value = format!(r#"{disposition}; filename="{fallback}""#);
    if fallback != filename {
        value.push_str("; filename*=UTF-8''");
        value.extend(utf8_percent_encode(filename, NON_ALPHANUMERIC));
    }

    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    #[test]
    fn trusts_bytes_over_extensions_and_requires_eligible_content_for_inline() {
        let request = DeliveryRequest::parse("/photos/cGhvdG8uanBn/raw").unwrap();
        let inline = DeliveryRequest::parse("/photos/cGhvdG8uanBn/raw/disposition:inline").unwrap();
        for (data, mime) in [
            (b"<html>".as_slice(), "text/html"),
            (b"<svg></svg>", "application/octet-stream"),
            (b"", "application/octet-stream"),
            (b"not an image", "application/octet-stream"),
        ] {
            let headers = raw(&request, data).unwrap();
            assert_eq!(headers.content_type, mime);
            assert_eq!(
                headers.content_disposition,
                r#"attachment; filename="photo.jpg""#
            );
            assert!(raw(&inline, data).is_none());
        }

        let headers = raw(&request, b"%PDF-1.7").unwrap();
        assert_eq!(headers.content_type, "application/pdf");
        assert!(headers.content_disposition.starts_with("inline;"));
    }

    #[test]
    fn transformations_replace_derived_extensions_and_preserve_compatible_custom_names() {
        for (object, expected) in [
            ("folder/photo.v2.jpeg", "photo.v2.webp"),
            ("folder/photo", "photo.webp"),
            ("folder/", "file.webp"),
            ("folder/invalid\nname.jpg", "file.webp"),
        ] {
            let path = format!(
                "/photos/{}/image/format:webp,disposition:inline",
                URL_SAFE_NO_PAD.encode(object)
            );
            let request = DeliveryRequest::parse(&path).unwrap();
            assert_eq!(
                image(&request, ImageFormat::Webp).content_disposition,
                format!(r#"inline; filename="{expected}""#)
            );
        }

        let name = URL_SAFE_NO_PAD.encode("café.WEBP");
        let path = format!("/photos/YQ/image/format:webp,disposition:attachment,filename:{name}");
        let request = DeliveryRequest::parse(&path).unwrap();
        assert_eq!(
            image(&request, ImageFormat::Webp).content_disposition,
            r#"attachment; filename="caf_.WEBP"; filename*=UTF-8''caf%C3%A9%2EWEBP"#
        );
    }

    #[test]
    fn generates_safe_filenames_and_honors_forced_downloads() {
        for (name, expected) in [
            ("dir/photo", "photo.jpg"),
            ("dir/..", "file.jpg"),
            ("dir/", "file.jpg"),
            ("dir/a\r\nb", "file.jpg"),
        ] {
            let path = format!(
                "/photos/{}/raw/disposition:attachment",
                URL_SAFE_NO_PAD.encode(name)
            );
            let request = DeliveryRequest::parse(&path).unwrap();
            let headers = raw(&request, include_bytes!("../test/fixtures/oriented.jpg")).unwrap();
            assert_eq!(
                headers.content_disposition,
                format!(r#"attachment; filename="{expected}""#)
            );
        }

        let name = URL_SAFE_NO_PAD.encode("café\"%.pdf");
        let path = format!("/docs/YQ/raw/filename:{name}");
        let request = DeliveryRequest::parse(&path).unwrap();
        let headers = raw(&request, b"%PDF-1.7").unwrap();
        assert_eq!(
            headers.content_disposition,
            r#"inline; filename="caf___.pdf"; filename*=UTF-8''caf%C3%A9%22%25%2Epdf"#
        );
    }
}
