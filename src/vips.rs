//! Synchronous, in-memory image processing with libvips.

mod ffi;

pub use ffi::init;

const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;
const MAX_DIMENSION: u32 = 8192;

#[derive(Debug)]
pub struct Webp {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Initialization,
    InvalidImage,
    LimitExceeded,
    Processing,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Initialization => "failed to initialize libvips with JPEG, WebP and ICC support",
            Self::InvalidImage => "invalid JPEG image",
            Self::LimitExceeded => "image exceeds processing limits",
            Self::Processing => "image processing failed",
        })
    }
}

impl std::error::Error for Error {}

/// Fit an oriented JPEG within both bounds without enlarging it, then encode WebP.
pub fn jpeg_to_webp(input: &[u8], max_width: u32, max_height: u32) -> Result<Webp, Error> {
    if input.len() > MAX_INPUT_BYTES
        || !(1..=MAX_DIMENSION).contains(&max_width)
        || !(1..=MAX_DIMENSION).contains(&max_height)
    {
        return Err(Error::LimitExceeded);
    }
    if input.is_empty() {
        return Err(Error::InvalidImage);
    }
    ffi::jpeg_to_webp(input, max_width, max_height, MAX_OUTPUT_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 96x48, EXIF orientation 6: the displayed image is 48x96.
    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");

    #[test]
    fn fits_the_oriented_image_and_strips_metadata() {
        let image = jpeg_to_webp(JPEG, 12, 64).unwrap();
        assert_eq!((image.width, image.height), (12, 24));
        assert_eq!(&image.bytes[..4], b"RIFF");
        // A single lossy VP8 chunk, not an extended WebP with EXIF or ICC.
        assert_eq!(&image.bytes[8..16], b"WEBPVP8 ");
    }

    #[test]
    fn respects_height_and_never_enlarges() {
        for (height, expected) in [(32, (16, 32)), (256, (48, 96))] {
            let image = jpeg_to_webp(JPEG, 256, height).unwrap();
            assert_eq!((image.width, image.height), expected);
        }
    }

    #[test]
    fn rejects_empty_truncated_and_non_jpeg_inputs() {
        let webp = jpeg_to_webp(JPEG, 24, 24).unwrap();
        for input in [&[][..], &JPEG[..128], &webp.bytes] {
            assert_eq!(
                jpeg_to_webp(input, 24, 24).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    #[test]
    fn rejects_invalid_bounds_before_calling_the_decoder() {
        for (width, height) in [(0, 1), (1, 0), (8193, 1), (1, u32::MAX)] {
            assert_eq!(
                jpeg_to_webp(&[], width, height).unwrap_err(),
                Error::LimitExceeded
            );
        }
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
                Error::LimitExceeded
            );
        }
    }

    #[test]
    fn accepts_the_exact_output_limit_and_discards_overflow() {
        let size = jpeg_to_webp(JPEG, 24, 48).unwrap().bytes.len();
        assert_eq!(
            ffi::jpeg_to_webp(JPEG, 24, 48, size).unwrap().bytes.len(),
            size
        );
        assert_eq!(
            ffi::jpeg_to_webp(JPEG, 24, 48, size - 1).unwrap_err(),
            Error::LimitExceeded
        );
    }
}
