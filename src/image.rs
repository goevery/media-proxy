//! Image Transformation limits for the proxy.

use crate::vips;

const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_OUTPUT_DIMENSION: u32 = 8_192;
const PROCESSING_LIMITS: vips::Limits = vips::Limits {
    max_input_dimension: 16_384,
    max_input_pixels: 50_000_000,
    max_output_bytes: 10 * 1024 * 1024,
};

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "not yet called by the HTTP stub")
)]
pub(crate) fn jpeg_to_webp(
    input: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<vips::Webp, vips::Error> {
    // Reject what we can before decoding. The remaining limits need the JPEG
    // header or the encoder's output, so pass them into the same native operation.
    if input.len() > MAX_INPUT_BYTES
        || max_width > MAX_OUTPUT_DIMENSION
        || max_height > MAX_OUTPUT_DIMENSION
    {
        return Err(vips::Error::LimitExceeded);
    }
    vips::jpeg_to_webp(input, max_width, max_height, PROCESSING_LIMITS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");

    #[test]
    fn rejects_oversized_inputs_and_requests_before_decoding() {
        let oversized = vec![0; MAX_INPUT_BYTES + 1];
        for (input, width, height) in [
            (oversized.as_slice(), 1, 1),
            (&[][..], 8193, 1),
            (&[][..], 1, 8193),
        ] {
            assert_eq!(
                jpeg_to_webp(input, width, height).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }
        let image = jpeg_to_webp(JPEG, 8192, 8192).unwrap();
        assert_eq!((image.width, image.height), (48, 96));
    }

    #[test]
    fn checks_input_dimensions_and_pixel_count_before_resizing() {
        let sof = JPEG.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();
        for (width, height) in [(16385_u16, 48_u16), (8000, 7000)] {
            let mut jpeg = JPEG.to_vec();
            jpeg[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
            jpeg[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
            assert_eq!(
                jpeg_to_webp(&jpeg, 12, 24).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }
    }
}
