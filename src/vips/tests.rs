use super::*;
use crate::transformation::ImageFormat;

// 96x48, EXIF orientation 6: the displayed image is 48x96.
const JPEG: &[u8] = include_bytes!("../../test/fixtures/oriented.jpg");
const PNG: &[u8] = include_bytes!("../../test/fixtures/alpha.png");
const WEBP: &[u8] = include_bytes!("../../test/fixtures/alpha.webp");
const AVIF: &[u8] = include_bytes!("../../test/fixtures/alpha.avif");
const LIMITS: Limits = Limits {
    max_input_dimension: 96,
    max_input_pixels: 96 * 48,
    max_output_dimension: 96,
    max_output_bytes: 4096,
};

fn png(width: Option<u32>, height: Option<u32>) -> ImageTransformation {
    ImageTransformation {
        format: ImageFormat::Png,
        width,
        height,
    }
}

fn to_webp(input: &[u8], width: u32, height: u32, limits: Limits) -> Result<EncodedImage, Error> {
    let options = ImageTransformation {
        format: ImageFormat::Webp,
        width: Some(width),
        height: Some(height),
    };

    transform(input, options, limits)
}

#[test]
fn native_api_accepts_compressed_bytes_for_every_input_format() {
    let inputs: &[(&str, &[u8])] = &[
        ("jpeg", JPEG),
        ("png", PNG),
        ("webp", WEBP),
        ("avif", AVIF),
        ("heic", include_bytes!("../../test/fixtures/opaque.heic")),
        ("gif", include_bytes!("../../test/fixtures/opaque.gif")),
        ("tiff", include_bytes!("../../test/fixtures/alpha.tiff")),
        ("jxl", include_bytes!("../../test/fixtures/alpha.jxl")),
        ("svg", include_bytes!("../../test/fixtures/alpha.svg")),
    ];
    // The HEIC coded canvas includes padding beyond its display crop.
    let limits = Limits {
        max_input_pixels: 96 * 64,
        ..LIMITS
    };
    let options = ImageTransformation {
        format: ImageFormat::Webp,
        width: Some(12),
        height: Some(12),
    };
    for &(name, input) in inputs {
        let converted =
            transform(input, options, limits).unwrap_or_else(|error| panic!("{name}: {error}"));
        let expected = if name == "jpeg" { (6, 12) } else { (12, 6) };
        assert_eq!((converted.width, converted.height), expected, "{name}");
        let small = Limits {
            max_input_dimension: 95,
            ..limits
        };
        assert_eq!(
            to_webp(input, 12, 12, small).unwrap_err(),
            Error::LimitExceeded,
            "{name}"
        );
    }
}

#[test]
fn fits_one_frame_within_the_canvas_limits_not_a_stack_of_frames() {
    for (name, input) in [
        (
            "apng",
            include_bytes!("../../test/fixtures/animated.png").as_slice(),
        ),
        (
            "gif",
            include_bytes!("../../test/fixtures/animated.gif").as_slice(),
        ),
        (
            "webp",
            include_bytes!("../../test/fixtures/animated.webp").as_slice(),
        ),
        (
            "jxl",
            include_bytes!("../../test/fixtures/animated.jxl").as_slice(),
        ),
    ] {
        let limits = Limits {
            max_input_pixels: 16 * 8,
            ..LIMITS
        };
        let options = png(Some(8), None);
        let output =
            transform(input, options, limits).unwrap_or_else(|error| panic!("{name}: {error}"));
        let pixels = ::image::load_from_memory(&output.bytes)
            .unwrap()
            .into_rgba8();
        assert_eq!(pixels.dimensions(), (8, 4), "{name}");
        assert!(
            pixels.pixels().all(|p| p.0 == [24, 156, 232, 255]),
            "{name}"
        );
        assert!(!output.bytes.windows(4).any(|w| w == b"acTL"), "{name}");

        let small = Limits {
            max_input_pixels: 16 * 8 - 1,
            ..limits
        };
        assert_eq!(
            transform(input, options, small).unwrap_err(),
            Error::LimitExceeded,
            "{name}"
        );
    }
}

#[test]
fn resizing_a_tiff_never_substitutes_a_smaller_page_for_the_first() {
    // The half-size second page could be mistaken for a pyramid level.
    let tiff = include_bytes!("../../test/fixtures/multiple.tiff");
    let output = transform(tiff, png(Some(24), None), LIMITS).unwrap();
    let pixels = ::image::load_from_memory(&output.bytes)
        .unwrap()
        .into_rgba8();
    assert_eq!(pixels.dimensions(), (24, 12));
    assert_eq!(pixels[(4, 6)].0, [24, 156, 232, 255]);
    assert_eq!(pixels[(20, 6)][3], 0);
}

#[test]
fn a_damaged_first_page_cannot_fall_back_to_a_valid_second_page() {
    let mut tiff = include_bytes!("../../test/fixtures/multiple.tiff").to_vec();
    // Break the deflate header in the first strip, leaving both directories intact.
    tiff[8] = 0;
    assert!(transform(&tiff, png(Some(24), None), LIMITS).is_err());
}

#[test]
fn rejects_truncated_and_concatenated_gifs() {
    let gif = include_bytes!("../../test/fixtures/opaque.gif");
    let joined = [gif.as_slice(), gif].concat();
    for data in [&gif[..gif.len() - 1], &joined] {
        assert_eq!(
            to_webp(data, 12, 12, LIMITS).unwrap_err(),
            Error::InvalidImage
        );
    }
}

#[test]
fn svg_checks_intrinsic_dimensions_and_fits_only_the_requested_axes() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 48"><rect width="96" height="48"/></svg>"#;
    let render = |height| transform(svg, png(None, height), LIMITS);
    let image = render(Some(48)).unwrap();
    assert_eq!((image.width, image.height), (96, 48));
    assert_eq!(render(Some(96)).unwrap_err(), Error::LimitExceeded);
    assert_eq!(render(None).unwrap_err(), Error::InvalidImage);

    for dimensions in ["width='97px' height='1'", "viewBox='0 0 96 49'"] {
        let xml = format!("<svg {dimensions}/>");
        assert_eq!(
            to_webp(xml.as_bytes(), 4, 4, LIMITS).unwrap_err(),
            Error::LimitExceeded
        );
    }
}

#[test]
fn svg_fits_the_intrinsic_aspect_ratio_and_checks_both_axes_before_rendering() {
    let render = |dimensions: &str, width, height| {
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' {dimensions}><rect width='100%' height='100%' fill='red'/></svg>"
        );
        transform(svg.as_bytes(), png(width, height), LIMITS)
    };

    // One intrinsic dimension scales the other by the viewBox aspect ratio.
    // The request cannot hide an oversized input behind a small thumbnail.
    for dimensions in [
        "width='96' viewBox='0 0 2 3'",
        "height='64px' viewBox='0 0 3 2'",
    ] {
        assert_eq!(
            render(dimensions, Some(4), Some(4)).unwrap_err(),
            Error::LimitExceeded
        );
    }

    for (dimensions, width, height, expected) in [
        ("width='72' viewBox='0 0 3 2'", None, Some(32), (48, 32)),
        ("height='48' viewBox='0 0 3 2'", Some(24), None, (24, 16)),
        ("viewBox='0 0 0.5 0.25'", Some(96), None, (96, 48)),
        ("width='11' height='11'", Some(25), Some(60), (25, 25)),
    ] {
        let image = render(dimensions, width, height).unwrap();
        assert_eq!((image.width, image.height), expected, "{dimensions}");
        let pixels = ::image::load_from_memory(&image.bytes).unwrap().to_rgba8();
        assert_eq!(pixels[(expected.0 / 2, expected.1 / 2)].0, [255, 0, 0, 255]);
    }
}

#[test]
fn svg_only_renders_validated_utf8_with_local_references() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 2">
        <defs><rect id="tile" width="2" height="2" fill="#123456"/></defs>
        <use href="#tile"/></svg>"##;
    let xml = format!("\u{feff}<?xml version='1.0' encoding='UTF-8'?>{svg}");
    let image = transform(xml.as_bytes(), png(Some(8), None), LIMITS).unwrap();
    let pixels = ::image::load_from_memory(&image.bytes).unwrap().to_rgba8();
    assert_eq!(pixels.dimensions(), (8, 8));
    assert_eq!(pixels[(4, 4)].0, [0x12, 0x34, 0x56, 255]);

    for xml in [
        format!("<?xml version='1.0' encoding='ISO-8859-1'?>{svg}"),
        format!("<!DOCTYPE svg SYSTEM 'file:///unavailable'>{svg}"),
        format!("<?xml-stylesheet href='style.css'?>{svg}"),
        svg.replace("#tile", "&#x68;ttps://example.org/#tile"),
        svg.replace("#123456", "u&#x72;l(https://example.org/a.svg#x)"),
        svg.replace("<use", "<use xml:base='file:///other.svg'"),
        svg.replace("<use", "<use xmlns='urn:untrusted'"),
        svg.replace("<use", "<use style='animation: test 1s'"),
        svg.replace("<use", "<use style='fill:u\\72l(file:///x)'"),
        svg.replace("<use", "<use style='fill:u/**/rl(file:///x)'"),
    ] {
        assert!(
            matches!(
                to_webp(xml.as_bytes(), 8, 8, LIMITS),
                Err(Error::InvalidImage)
            ),
            "{xml}"
        );
    }
}

#[test]
fn fits_the_oriented_image_and_strips_metadata() {
    let image = to_webp(JPEG, 12, 64, LIMITS).unwrap();

    assert_eq!((image.width, image.height), (12, 24));
    assert_eq!(&image.bytes[..4], b"RIFF");
    // A single lossy VP8 chunk, not an extended WebP with EXIF or ICC.
    assert_eq!(&image.bytes[8..16], b"WEBPVP8 ");
}

#[test]
fn converts_unprofiled_logluv_tiff_from_xyz_to_srgb() {
    // SGILog stores an 18% gray patch. Interpreting the decoded XYZ triplet
    // as device RGB instead of linear light clips every channel to white.
    let input = include_bytes!("../../test/fixtures/logluv.tiff");
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Webp] {
        let request = ImageTransformation {
            format,
            width: None,
            height: None,
        };
        let image = transform(input, request, LIMITS).unwrap();
        let pixel = ::image::load_from_memory(&image.bytes).unwrap().into_rgb8()[(0, 0)].0;
        assert!(
            pixel.iter().all(|v| v.abs_diff(118) <= 3),
            "{format:?}: {pixel:?}"
        );
    }
}

#[test]
fn keeps_grayscale_jpeg_single_channel_with_and_without_a_profile() {
    use ::image::{ColorType, GrayImage, Luma};
    use std::io::Cursor;

    let mut plain = Cursor::new(Vec::new());
    GrayImage::from_pixel(1, 1, Luma([128]))
        .write_to(&mut plain, ::image::ImageFormat::Png)
        .unwrap();
    let profiled = include_bytes!("../../test/fixtures/gray16.jxl");
    let request = ImageTransformation {
        format: ImageFormat::Jpeg,
        width: None,
        height: None,
    };

    for input in [plain.get_ref().as_slice(), profiled] {
        let image = transform(input, request, LIMITS).unwrap();
        let decoded = ::image::load_from_memory(&image.bytes).unwrap();
        assert_eq!(decoded.color(), ColorType::L8);
        assert!(decoded.to_luma8()[(0, 0)][0].abs_diff(128) <= 1);
    }
}

#[test]
fn reduces_standard_rgb16_to_eight_bits_without_a_profile_round_trip() {
    // The same sRGB samples (00ff, 8100, ff01), untagged and explicitly tagged.
    let tiff = include_bytes!("../../test/fixtures/rgb16.tiff");
    let jxl = include_bytes!("../../test/fixtures/rgb16.jxl");
    for input in [tiff.as_slice(), jxl] {
        let image = transform(input, png(None, None), LIMITS).unwrap();
        let decoded = ::image::load_from_memory(&image.bytes).unwrap();
        assert_eq!(decoded.as_rgb8().unwrap()[(0, 0)].0, [0, 129, 255]);
    }
}

#[test]
fn normalizes_png_transfer_functions_before_removing_color_metadata() {
    let (header, rest) = PNG.split_at(33);
    let levels = [1_000_000u32.to_be_bytes(), 750_000u32.to_be_bytes()].concat();
    let light = png_chunk(b"cLLI", &levels);
    for (transfer, expected) in [
        (Some(8), [87, 205, 245]),  // linear light
        (Some(13), [24, 156, 232]), // sRGB
        (None, [24, 156, 232]),
    ] {
        let color = transfer
            .map(|code| png_chunk(b"cICP", &[1, code, 0, 1]))
            .unwrap_or_default();
        let input = [header, &color, &light, rest].concat();
        let image = transform(&input, png(None, None), LIMITS).unwrap();
        let pixel = ::image::load_from_memory(&image.bytes).unwrap().into_rgb8()[(5, 5)].0;
        for (actual, reference) in pixel.into_iter().zip(expected) {
            assert!(actual.abs_diff(reference) <= 1, "{transfer:?}: {pixel:?}");
        }

        for tag in [b"cICP", b"cLLI"] {
            assert!(
                !image.bytes.windows(4).any(|w| w == tag),
                "{transfer:?}: {tag:?}"
            );
        }
    }
}

#[test]
fn converts_linear_sixteen_bit_rgb_to_srgb_before_removing_the_profile() {
    use ::image::{DynamicImage, ImageDecoder, ImageReader};
    use std::io::Cursor;

    // Half, quarter and one-eighth linear intensities, not sRGB code values.
    let linear = include_bytes!("../../test/fixtures/linear.png");
    let image = transform(linear, png(None, None), LIMITS).unwrap();
    let mut decoder = ImageReader::new(Cursor::new(&image.bytes))
        .with_guessed_format()
        .unwrap()
        .into_decoder()
        .unwrap();
    assert_eq!(decoder.dimensions(), (1, 1));
    assert!(decoder.icc_profile().unwrap().is_none());

    let pixel = DynamicImage::from_decoder(decoder).unwrap().into_rgb8()[(0, 0)].0;
    for (value, expected) in pixel.into_iter().zip([188, 137, 99]) {
        assert!(value.abs_diff(expected) <= 1, "got {pixel:?}");
    }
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
        b"GIF89a",
    ] {
        assert_eq!(
            to_webp(input, 24, 24, LIMITS).unwrap_err(),
            Error::InvalidImage
        );
    }

    assert_eq!(
        to_webp(b"RIFF\x04\0\0\0WAVE", 24, 24, LIMITS).unwrap_err(),
        Error::UnsupportedFormat
    );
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
fn apng_uses_the_first_animation_frame_even_when_the_default_image_is_separate() {
    // The default PNG has three bands. The animation begins with a smaller
    // blue rectangle at (32, 8) on a transparent canvas.
    let (header, rest) = PNG.split_at(33);
    let (poster, end) = rest.split_at(rest.len() - 12);
    let animation = png_chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut control = [0; 26];
    control[7] = 16;
    control[11] = 8;
    control[15] = 32;
    control[19] = 8;
    let frame = png_chunk(b"fcTL", &control);
    let blue = include_bytes!("../../test/fixtures/animated.png");
    let start = blue.windows(4).position(|b| b == b"IDAT").unwrap();
    let size = u32::from_be_bytes(blue[start - 4..start].try_into().unwrap()) as usize;
    let data = png_chunk(
        b"fdAT",
        &[&1u32.to_be_bytes()[..], &blue[start + 4..start + 4 + size]].concat(),
    );
    let input = [header, &animation, poster, &frame, &data, end].concat();
    let empty_poster = [
        header,
        &animation,
        &png_chunk(b"IDAT", &[]),
        &frame,
        &data,
        end,
    ]
    .concat();
    assert!(transform(&empty_poster, png(None, None), LIMITS).is_err());

    let output = transform(&input, png(None, None), LIMITS).unwrap();
    let pixels = ::image::load_from_memory(&output.bytes)
        .unwrap()
        .into_rgba8();
    assert_eq!(pixels.dimensions(), (96, 48));
    assert_eq!(pixels[(0, 0)][3], 0);
    assert_eq!(pixels[(32, 8)].0, [24, 156, 232, 255]);
    assert_eq!(pixels[(47, 15)].0, [24, 156, 232, 255]);
    assert_eq!(pixels[(48, 16)][3], 0);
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
fn validates_animation_framing_even_after_the_selected_frame() {
    let apng = include_bytes!("../../test/fixtures/animated.png");
    let gif = include_bytes!("../../test/fixtures/animated.gif");
    let webp = include_bytes!("../../test/fixtures/animated.webp");

    // Drop the last frame's data, retaining valid checksums and IEND.
    let end = apng.len() - 12;
    let last = apng.windows(4).position(|s| s == b"fdAT").unwrap() - 4;
    let missing = [&apng[..last], &apng[end..]].concat();
    let mut payload = apng[last + 8..end - 4].to_vec();
    payload[..4].copy_from_slice(&3u32.to_be_bytes()); // Expected sequence number 2.
    let gap = [&apng[..last], &png_chunk(b"fdAT", &payload), &apng[end..]].concat();

    // Keep the RIFF length consistent but truncate the second ANMF.
    let short = webp_with_chunks(&[&webp[12..webp.len() - 2]]);
    let mut bad_frame = webp.to_vec();
    let frame = webp.windows(4).rposition(|s| s == b"ANMF").unwrap();
    bad_frame[frame + 8] = 1; // Offset moves it outside the canvas.
    let mut wrong_size = webp.to_vec();
    wrong_size[frame + 14] -= 1; // Declares a narrower frame than the bitstream.

    for input in [
        &missing[..],
        &gap,
        &gif[..gif.len() - 1],
        &short,
        &bad_frame,
        &wrong_size,
    ] {
        assert!(transform(input, png(None, None), LIMITS).is_err());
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
fn reads_the_first_avif_frame_without_requiring_a_primary_still() {
    // Turn the optional metadata box with the still image into free space.
    let mut sequence = include_bytes!("../../test/fixtures/animated.avif").to_vec();
    let meta = sequence.windows(4).position(|b| b == b"meta").unwrap();
    sequence[meta..meta + 4].copy_from_slice(b"free");
    let image = transform(&sequence, png(Some(48), None), LIMITS).unwrap();
    let pixels = ::image::load_from_memory(&image.bytes)
        .unwrap()
        .into_rgba8();
    assert_eq!(pixels.dimensions(), (48, 24));
    assert!(pixels[(8, 12)][2] > 220);
    assert!(pixels[(24, 12)][3].abs_diff(128) <= 2);
    assert_eq!(pixels[(40, 12)][3], 0);

    let small = Limits {
        max_input_pixels: 96 * 48 - 1,
        ..LIMITS
    };
    assert_eq!(
        to_webp(&sequence, 12, 12, small).unwrap_err(),
        Error::LimitExceeded
    );
}

#[test]
fn normalizes_first_frame_colors_from_heif_track_profiles() {
    let linear = include_bytes!("../../test/fixtures/animated-linear.avif");
    let icc = include_bytes!("../../test/fixtures/animated-icc.avif");
    for (name, input) in [("nclx", linear.as_slice()), ("icc", icc.as_slice())] {
        let output = transform(input, png(None, None), LIMITS).unwrap();
        let pixels = ::image::load_from_memory(&output.bytes)
            .unwrap()
            .into_rgba8();
        let pixel = pixels[(16, 24)].0;
        for (actual, expected) in pixel.into_iter().zip([87, 205, 245, 255]) {
            assert!(actual.abs_diff(expected) <= 3, "{name}: {pixel:?}");
        }
        assert!(!output.bytes.windows(4).any(|w| w == b"iCCP"));
    }
}

#[test]
fn rejects_incomplete_concatenated_and_misbranded_avif() {
    let sequence = include_bytes!("../../test/fixtures/animated.avif");
    // Declaring a still-image brand doesn't remove the movie tracks.
    let mut disguised = sequence.to_vec();
    disguised[8..12].copy_from_slice(b"avif");
    disguised[20..28].copy_from_slice(b"mif1miaf");

    // A video track must not be accepted just because the file has an AVIF poster.
    let mut video = sequence.to_vec();
    let handler = video.windows(4).rposition(|b| b == b"pict").unwrap();
    video[handler..handler + 4].copy_from_slice(b"vide");

    for input in [
        disguised.as_slice(),
        &video,
        &sequence[..sequence.len() - 1],
        &AVIF[..AVIF.len() - 1],
        &[AVIF, AVIF].concat(),
        &[AVIF, b"extra"].concat(),
    ] {
        assert!(to_webp(input, 48, 24, LIMITS).is_err());
    }

    let image = to_webp(AVIF, 48, 24, LIMITS).unwrap();
    assert_eq!((image.width, image.height), (48, 24));
}

#[test]
fn rejects_hevc_under_an_avif_brand() {
    let mut disguised = include_bytes!("../../test/fixtures/opaque.heic").to_vec();
    disguised[8..12].copy_from_slice(b"avif");
    assert_eq!(
        to_webp(&disguised, 48, 24, LIMITS).unwrap_err(),
        Error::InvalidImage
    );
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
        for input in [JPEG, PNG, WEBP, AVIF] {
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
    for format in [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::Webp,
        ImageFormat::Avif,
    ] {
        for input in [JPEG, PNG, WEBP, AVIF] {
            let encode = |max_output_bytes| {
                transform(
                    input,
                    ImageTransformation {
                        format,
                        width: Some(24),
                        height: Some(48),
                    },
                    Limits {
                        max_output_bytes,
                        ..LIMITS
                    },
                )
            };
            let size = encode(LIMITS.max_output_bytes).unwrap().bytes.len();

            assert_eq!(encode(size).unwrap().bytes.len(), size);
            assert_eq!(encode(size - 1).unwrap_err(), Error::OutputTooLarge);
        }
    }
}
