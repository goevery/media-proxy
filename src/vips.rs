//! Synchronous, in-memory image processing with libvips.

mod ffi;

/// Hard limits on the input, the fitted image and the encoded bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) max_input_dimension: u32,
    pub(crate) max_input_pixels: u64,
    pub(crate) max_output_dimension: u32,
    pub(crate) max_output_bytes: usize,
}

#[derive(Debug)]
pub(crate) struct Webp {
    pub(crate) bytes: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Initialization,
    InvalidImage,
    LimitExceeded,
    Processing,
}

pub(crate) use ffi::init;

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
pub(crate) fn jpeg_to_webp(
    input: &[u8],
    max_width: u32,
    max_height: u32,
    limits: Limits,
) -> Result<Webp, Error> {
    // libvips takes positive, signed dimensions.
    let dimensions = 1..=std::ffi::c_int::MAX as u32;
    if !dimensions.contains(&max_width) || !dimensions.contains(&max_height) {
        return Err(Error::LimitExceeded);
    }

    check_jpeg_framing(input)?;

    ffi::jpeg_to_webp(input, max_width, max_height, limits)
}

// libjpeg stops at the first end marker. Require one complete datastream,
// skipping length-delimited segments that may contain JPEG thumbnails.
fn check_jpeg_framing(input: &[u8]) -> Result<(), Error> {
    use Error::InvalidImage;

    let mut remaining = input.strip_prefix(b"\xff\xd8").ok_or(InvalidImage)?;
    while let Some(offset) = memchr::memchr(0xff, remaining) {
        remaining = &remaining[offset + 1..];
        while let [0xff, rest @ ..] = remaining {
            remaining = rest; // Marker fill bytes.
        }

        let (&marker, payload) = remaining.split_first().ok_or(InvalidImage)?;
        remaining = match marker {
            0x00 | 0x01 | 0xd0..=0xd7 => payload, // Stuffed data, TEM or restart.
            0xd9 if payload.is_empty() => return Ok(()),
            0xd8 | 0xd9 => return Err(InvalidImage),
            _ => {
                // The big-endian length includes its own two bytes.
                let length = u16::from_be_bytes(*payload.first_chunk().ok_or(InvalidImage)?);
                if length < 2 {
                    return Err(InvalidImage);
                }

                payload.get(usize::from(length)..).ok_or(InvalidImage)?
            }
        };
    }

    Err(InvalidImage)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 96x48, EXIF orientation 6: the displayed image is 48x96.
    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");
    const LIMITS: Limits = Limits {
        max_input_dimension: 96,
        max_input_pixels: 96 * 48,
        max_output_dimension: 96,
        max_output_bytes: 4096,
    };

    #[test]
    fn fits_the_oriented_image_and_strips_metadata() {
        let image = jpeg_to_webp(JPEG, 12, 64, LIMITS).unwrap();

        assert_eq!((image.width, image.height), (12, 24));
        assert_eq!(&image.bytes[..4], b"RIFF");
        // A single lossy VP8 chunk, not an extended WebP with EXIF or ICC.
        assert_eq!(&image.bytes[8..16], b"WEBPVP8 ");
    }

    #[test]
    fn respects_height_and_never_enlarges() {
        for (height, expected) in [(32, (16, 32)), (256, (48, 96))] {
            let image = jpeg_to_webp(JPEG, 256, height, LIMITS).unwrap();

            assert_eq!((image.width, image.height), expected);
        }
    }

    #[test]
    fn rejects_empty_truncated_and_non_jpeg_inputs() {
        let webp = jpeg_to_webp(JPEG, 24, 24, LIMITS).unwrap();

        for input in [&[][..], &JPEG[..128], &webp.bytes] {
            assert_eq!(
                jpeg_to_webp(input, 24, 24, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    #[test]
    fn rejects_malformed_marker_lengths_and_trailing_data() {
        for input in [
            b"\xff\xd8\xff".as_slice(),
            b"\xff\xd8\xff\xe1\x00",
            b"\xff\xd8\xff\xe1\x00\x01\xff\xd9",
            b"\xff\xd8\xff\xe1\xff\xff\xff\xd9",
        ] {
            assert_eq!(check_jpeg_framing(input), Err(Error::InvalidImage));
        }

        let trailing = [JPEG, b"extra"].concat();
        assert_eq!(check_jpeg_framing(&trailing), Err(Error::InvalidImage));
    }

    #[test]
    fn rejects_multiple_jpeg_streams_but_allows_an_embedded_thumbnail() {
        // A JFXX APP0 segment can contain a complete JPEG thumbnail.
        let mut input = b"\xff\xd8\xff\xe0".to_vec();
        let length = (2 + b"JFXX\0\x10".len() + JPEG.len()) as u16;
        input.extend_from_slice(&length.to_be_bytes());
        input.extend_from_slice(b"JFXX\0\x10");
        input.extend_from_slice(JPEG);
        input.extend_from_slice(&JPEG[2..]);

        let image = jpeg_to_webp(&input, 12, 64, LIMITS).unwrap();
        assert_eq!((image.width, image.height), (12, 24));

        input.extend_from_slice(JPEG);
        assert_eq!(
            jpeg_to_webp(&input, 12, 64, LIMITS).unwrap_err(),
            Error::InvalidImage
        );
    }

    #[test]
    fn rejects_invalid_bounds_before_calling_the_decoder() {
        for (width, height) in [(0, 1), (1, 0), (u32::MAX, 1), (1, u32::MAX)] {
            assert_eq!(
                jpeg_to_webp(&[], width, height, LIMITS).unwrap_err(),
                Error::LimitExceeded
            );
        }
    }

    #[test]
    fn enforces_the_callers_input_limits_before_resizing() {
        for limits in [
            Limits {
                max_input_dimension: 95,
                ..LIMITS
            },
            Limits {
                max_input_pixels: 96 * 48 - 1,
                ..LIMITS
            },
        ] {
            assert_eq!(
                jpeg_to_webp(JPEG, 12, 24, limits).unwrap_err(),
                Error::LimitExceeded
            );
        }
    }

    #[test]
    fn rejects_an_oversized_result_instead_of_resizing_again() {
        let limits = Limits {
            max_output_dimension: 24,
            ..LIMITS
        };
        let image = jpeg_to_webp(JPEG, 12, 96, limits).unwrap();

        assert_eq!((image.width, image.height), (12, 24));
        assert_eq!(
            jpeg_to_webp(JPEG, 13, 96, limits).unwrap_err(),
            Error::LimitExceeded
        );
    }

    #[test]
    fn accepts_the_exact_output_limit_and_discards_overflow() {
        let encode = |max_output_bytes| {
            jpeg_to_webp(
                JPEG,
                24,
                48,
                Limits {
                    max_output_bytes,
                    ..LIMITS
                },
            )
        };

        let size = encode(LIMITS.max_output_bytes).unwrap().bytes.len();

        assert_eq!(encode(size).unwrap().bytes.len(), size);
        assert_eq!(encode(size - 1).unwrap_err(), Error::LimitExceeded);
    }
}
