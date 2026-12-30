//! Image Transformation delivery and processing limits.

use crate::delivery::{ImageFormat, ImageTransformation, MAX_OUTPUT_DIMENSION};
use crate::server::{AuthorizedDelivery, NOT_IMPLEMENTED};
use crate::{gcs, vips};
use hyper::StatusCode;

const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const PROCESSING_LIMITS: vips::Limits = vips::Limits {
    max_input_dimension: 16_384,
    max_input_pixels: 50_000_000,
    max_output_dimension: MAX_OUTPUT_DIMENSION,
    max_output_bytes: 10 * 1024 * 1024,
};

#[derive(Debug, PartialEq, Eq)]
enum TransformError {
    UnsupportedFormat,
    Processing(vips::Error),
}

pub(crate) fn serve(
    delivery: AuthorizedDelivery<'_>,
    _storage: &gcs::Client,
) -> (StatusCode, &'static str) {
    debug_assert!(!delivery.is_raw());

    NOT_IMPLEMENTED
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "not yet called by the HTTP stub")
)]
fn transform_jpeg(
    input: &[u8],
    transformation: &ImageTransformation,
) -> Result<vips::Webp, TransformError> {
    if transformation.format != ImageFormat::Webp {
        return Err(TransformError::UnsupportedFormat);
    }

    if input.len() > MAX_INPUT_BYTES {
        return Err(TransformError::Processing(vips::Error::LimitExceeded));
    }

    // Only explicit bounds request resizing. Leave omitted axes unconstrained
    // for any eligible input, then enforce the output limit before encoding.
    let width = transformation
        .width
        .unwrap_or(PROCESSING_LIMITS.max_input_dimension);
    let height = transformation
        .height
        .unwrap_or(PROCESSING_LIMITS.max_input_dimension);

    vips::jpeg_to_webp(input, width, height, PROCESSING_LIMITS).map_err(TransformError::Processing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::DeliveryRequest;

    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");

    fn transformation(options: &str) -> ImageTransformation {
        DeliveryRequest::parse(&format!("/photos/cGhvdG8uanBn/image/{options}"))
            .unwrap()
            .transformation
            .unwrap()
    }

    #[test]
    fn fits_the_oriented_jpeg_to_only_the_requested_bounds() {
        for (options, expected) in [
            ("format:webp", (48, 96)),
            ("width:12,format:webp", (12, 24)),
            ("height:32,format:webp", (16, 32)),
            ("width:32,height:24,format:webp", (12, 24)),
            ("width:8192,height:8192,format:webp", (48, 96)),
        ] {
            let image = transform_jpeg(JPEG, &transformation(options)).unwrap();

            assert_eq!((image.width, image.height), expected, "{options}");
            assert_eq!(&image.bytes[8..12], b"WEBP");
        }
    }

    #[test]
    fn never_substitutes_webp_for_another_format() {
        for options in ["format:jpeg", "format:png", "format:avif"] {
            assert_eq!(
                transform_jpeg(JPEG, &transformation(options)).unwrap_err(),
                TransformError::UnsupportedFormat
            );
        }
    }

    #[test]
    fn rejects_oversized_input_before_decoding() {
        let oversized = vec![0; MAX_INPUT_BYTES + 1];

        assert_eq!(
            transform_jpeg(&oversized, &transformation("format:webp")).unwrap_err(),
            TransformError::Processing(vips::Error::LimitExceeded)
        );
    }

    #[test]
    fn rejects_oversized_results_without_implicitly_resizing() {
        // 12,288 × 12. A height of 9 would still leave the result 9,216 pixels wide.
        let wide = include_bytes!("../test/fixtures/wide.jpg");

        for options in ["format:webp", "height:9,format:webp"] {
            assert_eq!(
                transform_jpeg(wide, &transformation(options)).unwrap_err(),
                TransformError::Processing(vips::Error::LimitExceeded)
            );
        }

        let image = transform_jpeg(wide, &transformation("width:8192,format:webp")).unwrap();

        assert_eq!((image.width, image.height), (8192, 8));
    }

    #[test]
    fn checks_input_dimensions_and_pixel_count_before_resizing() {
        let sof = JPEG.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();

        for (width, height, options) in [
            (16385_u16, 48_u16, "width:12,format:webp"),
            (8000, 7000, "height:24,format:webp"),
        ] {
            let mut jpeg = JPEG.to_vec();
            jpeg[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
            jpeg[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());

            assert_eq!(
                transform_jpeg(&jpeg, &transformation(options)).unwrap_err(),
                TransformError::Processing(vips::Error::LimitExceeded),
                "{options}"
            );
        }
    }
}
