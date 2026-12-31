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
            Self::Initialization => {
                "failed to initialize libvips with JPEG, PNG, WebP and ICC support"
            }
            Self::InvalidImage => "invalid or unsupported image",
            Self::LimitExceeded => "image exceeds processing limits",
            Self::Processing => "image processing failed",
        })
    }
}

impl std::error::Error for Error {}

/// Fit a static image within both bounds without enlarging it, then encode WebP.
pub(crate) fn to_webp(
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

    if let Some(markers) = input.strip_prefix(b"\xff\xd8") {
        check_jpeg_framing(markers)?;
    } else if let Some(chunks) = input.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        check_png_framing(chunks)?;
    } else if let Some(riff) = input.strip_prefix(b"RIFF") {
        check_webp_framing(riff)?;
    } else {
        return Err(Error::InvalidImage);
    }

    ffi::to_webp(input, max_width, max_height, limits)
}

// libjpeg stops at the first end marker. Require one complete datastream,
// skipping length-delimited segments that may contain JPEG thumbnails.
fn check_jpeg_framing(mut remaining: &[u8]) -> Result<(), Error> {
    use Error::InvalidImage;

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

// A PNG loader can stop after decoding the default image. Inspect the whole
// container first, including animation chunks and checksums after the pixels.
fn check_png_framing(mut remaining: &[u8]) -> Result<(), Error> {
    use Error::InvalidImage;
    use Section::*;

    enum Section {
        Start,
        Header,
        Palette,
        Data,
        AfterData,
    }

    let mut section = Start;
    loop {
        // The length counts only the payload. The CRC covers the type and payload.
        let (length, rest) = remaining.split_first_chunk().ok_or(InvalidImage)?;
        let length = u32::from_be_bytes(*length) as usize;
        let size = length.checked_add(4).ok_or(InvalidImage)?;
        let (chunk, rest) = rest.split_at_checked(size).ok_or(InvalidImage)?;
        let (crc, rest) = rest.split_first_chunk().ok_or(InvalidImage)?;
        if crc32fast::hash(chunk) != u32::from_be_bytes(*crc) {
            return Err(InvalidImage);
        }

        // PNG reserves the third letter of each chunk type as uppercase.
        let kind = &chunk[..4];
        if !kind.iter().all(u8::is_ascii_alphabetic) || kind[2].is_ascii_lowercase() {
            return Err(InvalidImage);
        }

        section = match (section, kind) {
            (Start, b"IHDR") if length == 13 => Header,
            (Start, _) | (_, b"acTL" | b"fcTL" | b"fdAT") => return Err(InvalidImage),
            (Header, b"PLTE") if (3..=768).contains(&length) && length.is_multiple_of(3) => Palette,
            (Header | Palette | Data, b"IDAT") => Data,
            (Data | AfterData, b"IEND") if length == 0 && rest.is_empty() => return Ok(()),
            // Only ancillary chunks may be skipped. IDAT chunks must be consecutive.
            _ if kind[0].is_ascii_uppercase() => return Err(InvalidImage),
            (Data, _) => AfterData,
            (section, _) => section,
        };
        remaining = rest;
    }
}

// A WebP decoder can stop at the first bitstream or ignore bytes outside
// the declared RIFF size. Require exactly one complete, static image.
fn check_webp_framing(riff: &[u8]) -> Result<(), Error> {
    use Error::InvalidImage;

    const ICC: u8 = 0x20;
    const ALPHA: u8 = 0x10;
    const EXIF: u8 = 0x08;
    const XMP: u8 = 0x04;

    let (size, contents) = riff.split_first_chunk().ok_or(InvalidImage)?;
    if u32::from_le_bytes(*size) as usize != contents.len() {
        return Err(InvalidImage);
    }

    let mut chunks = contents.strip_prefix(b"WEBP").ok_or(InvalidImage)?;
    let (kind, header) = read_webp_chunk(&mut chunks)?;
    let flags = match kind {
        b"VP8 " | b"VP8L" if chunks.is_empty() => return Ok(()),
        b"VP8X" if header.len() == 10 => header[0],
        _ => return Err(InvalidImage),
    };

    let mut features = 0;
    let mut has_image = false;
    while !chunks.is_empty() {
        let (kind, payload) = read_webp_chunk(&mut chunks)?;
        let before_pixels = !has_image && features & ALPHA == 0;
        match kind {
            b"ANIM" | b"ANMF" | b"VP8X" => return Err(InvalidImage),
            b"ICCP" if before_pixels => features |= ICC,
            b"EXIF" => features |= EXIF,
            b"XMP " => features |= XMP,
            b"ALPH" if before_pixels => features |= ALPHA,
            b"VP8 " if !has_image => has_image = true,
            b"VP8L" if before_pixels => {
                // VP8L carries its own alpha. If its header hints at transparency
                // but VP8X omits the alpha flag, libvips discards that channel.
                let alpha_hint = payload.get(4).ok_or(InvalidImage)? & 0x10 != 0;
                if alpha_hint || flags & ALPHA != 0 {
                    features |= ALPHA;
                }

                has_image = true;
            }
            b"ICCP" | b"ALPH" | b"VP8 " | b"VP8L" => return Err(InvalidImage),
            _ => (), // Unknown chunks may contain arbitrary application data.
        }
    }

    // libwebp also checks the animation flag when reading the dimensions.
    if !has_image || features != flags & (ICC | ALPHA | EXIF | XMP) {
        return Err(InvalidImage);
    }

    Ok(())
}

fn read_webp_chunk<'a>(chunks: &mut &'a [u8]) -> Result<(&'a [u8; 4], &'a [u8]), Error> {
    use Error::InvalidImage;

    let (kind, rest) = chunks.split_first_chunk().ok_or(InvalidImage)?;
    let (size, rest) = rest.split_first_chunk().ok_or(InvalidImage)?;
    let size = u32::from_le_bytes(*size) as usize;
    let (payload, rest) = rest.split_at_checked(size).ok_or(InvalidImage)?;

    // Odd-sized chunks have a zero pad byte outside the declared payload.
    *chunks = if size % 2 == 1 {
        rest.strip_prefix(&[0]).ok_or(InvalidImage)?
    } else {
        rest
    };

    Ok((kind, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 96x48, EXIF orientation 6: the displayed image is 48x96.
    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");
    const PNG: &[u8] = include_bytes!("../test/fixtures/alpha.png");
    const WEBP: &[u8] = include_bytes!("../test/fixtures/alpha.webp");
    const LIMITS: Limits = Limits {
        max_input_dimension: 96,
        max_input_pixels: 96 * 48,
        max_output_dimension: 96,
        max_output_bytes: 4096,
    };

    #[test]
    fn fits_the_oriented_image_and_strips_metadata() {
        let image = to_webp(JPEG, 12, 64, LIMITS).unwrap();

        assert_eq!((image.width, image.height), (12, 24));
        assert_eq!(&image.bytes[..4], b"RIFF");
        // A single lossy VP8 chunk, not an extended WebP with EXIF or ICC.
        assert_eq!(&image.bytes[8..16], b"WEBPVP8 ");
    }

    #[test]
    fn respects_height_and_never_enlarges() {
        for (height, expected) in [(32, (16, 32)), (256, (48, 96))] {
            let image = to_webp(JPEG, 256, height, LIMITS).unwrap();

            assert_eq!((image.width, image.height), expected);
        }
    }

    #[test]
    fn rejects_empty_truncated_and_unsupported_inputs() {
        for input in [
            &[][..],
            &JPEG[..128],
            &PNG[..PNG.len() - 1],
            &WEBP[..WEBP.len() - 1],
            b"RIFF\x04\0\0\0WAVE",
            b"GIF89a",
        ] {
            assert_eq!(
                to_webp(input, 24, 24, LIMITS).unwrap_err(),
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
            assert_eq!(
                to_webp(input, 12, 64, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }

        let trailing = [JPEG, b"extra"].concat();
        assert_eq!(
            to_webp(&trailing, 12, 64, LIMITS).unwrap_err(),
            Error::InvalidImage
        );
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

        let image = to_webp(&input, 12, 64, LIMITS).unwrap();
        assert_eq!((image.width, image.height), (12, 24));

        input.extend_from_slice(JPEG);
        assert_eq!(
            to_webp(&input, 12, 64, LIMITS).unwrap_err(),
            Error::InvalidImage
        );
    }

    #[test]
    fn rejects_corrupt_or_incomplete_png_chunks_and_trailing_images() {
        let mut oversized = PNG.to_vec();
        oversized[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        let mut bad_crc = PNG.to_vec();
        *bad_crc.last_mut().unwrap() ^= 1;
        let multiple = [PNG, PNG].concat();

        for input in [&oversized[..], &bad_crc, &PNG[..PNG.len() - 12], &multiple] {
            assert_eq!(
                to_webp(input, 12, 64, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    fn png_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let chunk = [kind.as_slice(), payload].concat();
        let length = (payload.len() as u32).to_be_bytes();
        let crc = crc32fast::hash(&chunk).to_be_bytes();

        [&length[..], &chunk, &crc].concat()
    }

    #[test]
    fn rejects_duplicate_palettes_and_nonconsecutive_png_data() {
        // An RGBA PNG may include a suggested palette. It may also split the
        // compressed pixels across consecutive IDAT chunks, even empty ones.
        let (header, rest) = PNG.split_at(33);
        let palette = png_chunk(b"PLTE", &[24, 156, 232]);
        let (image, end) = PNG.split_at(PNG.len() - 12);
        let data = png_chunk(b"IDAT", &[]);
        let comment = png_chunk(b"tEXt", b"Comment\0text");

        let valid = [image, &data, &comment, end].concat();
        assert!(to_webp(&valid, 12, 64, LIMITS).is_ok());

        for invalid in [
            [header, &palette, &palette, rest].concat(),
            [image, &comment, &data, end].concat(),
        ] {
            assert_eq!(
                to_webp(&invalid, 12, 64, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    #[test]
    fn checks_png_chunk_types_not_strings_inside_metadata() {
        // The static fixture already contains all three APNG names in a comment.
        // Inject real chunks between the pixel data and the final IEND.
        let (image, end) = PNG.split_at(PNG.len() - 12);
        assert!(to_webp(PNG, 12, 64, LIMITS).is_ok());

        for kind in [
            b"acTL", b"fcTL", b"fdAT", b"IHDR", b"IEND", b"ABCD", b"text", b"aaA0",
        ] {
            let input = [image, &png_chunk(kind, &[0; 8]), end].concat();
            assert_eq!(
                to_webp(&input, 12, 64, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    fn webp_with_chunks(chunks: &[&[u8]]) -> Vec<u8> {
        let mut input = b"RIFF\0\0\0\0WEBP".to_vec();
        for chunk in chunks {
            input.extend_from_slice(chunk);
        }

        let size = (input.len() - 8) as u32;
        input[4..8].copy_from_slice(&size.to_le_bytes());

        input
    }

    #[test]
    fn requires_one_complete_webp_bitstream() {
        // The JPEG produces a simple lossy WebP. The fixture is simple lossless.
        let lossy = to_webp(JPEG, 24, 48, LIMITS).unwrap();
        let fitted = to_webp(&lossy.bytes, 12, 48, LIMITS).unwrap();
        assert_eq!((fitted.width, fitted.height), (12, 24));

        let lossless = &WEBP[12..];
        for input in [
            [WEBP, WEBP].concat(),
            webp_with_chunks(&[lossless, lossless]),
            webp_with_chunks(&[&lossy.bytes[12..], lossless]),
            webp_with_chunks(&[b"VP8L\xff\xff\xff\xff"]),
            webp_with_chunks(&[b"VP8L\x08\0\0\0", &WEBP[20..24]]),
        ] {
            assert_eq!(
                to_webp(&input, 12, 24, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }

        // Complete RIFF and VP8L headers, but not enough compressed pixels.
        let damaged = webp_with_chunks(&[b"VP8L\x0c\0\0\0", &WEBP[20..32]]);
        assert!(to_webp(&damaged, 2, 1, LIMITS).is_err());
    }

    #[test]
    fn checks_webp_animation_flags_and_chunks_without_scanning_their_contents() {
        // Extend the 96x48 lossless fixture. VP8X stores each dimension minus one.
        let header = b"VP8X\x0a\0\0\0\x10\0\0\0\x5f\0\0\x2f\0\0";
        let image = &WEBP[12..];
        let comment = b"TEST\x09\0\0\0ANIM ANMF\0";
        let valid = webp_with_chunks(&[header, image, comment]);
        assert!(to_webp(&valid, 48, 24, LIMITS).is_ok());

        for chunk in [
            b"ANIM\x06\0\0\0\0\0\0\0\0\0".as_slice(),
            b"ANMF\0\0\0\0",
            b"TEST\x01\0\0\0ab", // Nonzero padding.
            b"TEST\x01\0\0\0a",  // Missing padding.
            header,
            image,
        ] {
            let input = webp_with_chunks(&[header, image, chunk]);
            assert_eq!(
                to_webp(&input, 48, 24, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }

        // Animation, missing EXIF, undeclared alpha.
        for flags in [0x12, 0x18, 0x00] {
            let mut input = valid.clone();
            input[20] = flags;
            assert_eq!(
                to_webp(&input, 48, 24, LIMITS).unwrap_err(),
                Error::InvalidImage
            );
        }
    }

    #[test]
    fn rejects_invalid_bounds_before_calling_the_decoder() {
        for (width, height) in [(0, 1), (1, 0), (u32::MAX, 1), (1, u32::MAX)] {
            assert_eq!(
                to_webp(&[], width, height, LIMITS).unwrap_err(),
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
            for input in [JPEG, PNG, WEBP] {
                assert_eq!(
                    to_webp(input, 12, 24, limits).unwrap_err(),
                    Error::LimitExceeded
                );
            }
        }
    }

    #[test]
    fn rejects_an_oversized_result_instead_of_resizing_again() {
        let limits = Limits {
            max_output_dimension: 24,
            ..LIMITS
        };
        let image = to_webp(JPEG, 12, 96, limits).unwrap();

        assert_eq!((image.width, image.height), (12, 24));
        assert_eq!(
            to_webp(JPEG, 13, 96, limits).unwrap_err(),
            Error::LimitExceeded
        );
    }

    #[test]
    fn accepts_the_exact_output_limit_and_discards_overflow() {
        for input in [JPEG, PNG, WEBP] {
            let encode = |max_output_bytes| {
                to_webp(
                    input,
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
}
