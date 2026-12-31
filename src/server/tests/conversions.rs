//! Exercise the conversion matrix through h2c, decoding the response independently of libvips.

use super::*;
use ::image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use std::io::Cursor;

const PATH: &str = "/private-media/photo.jpg";
const INPUTS: &[(&str, &[u8])] = &[
    ("jpeg", JPEG),
    ("png", include_bytes!("../../../test/fixtures/alpha.png")),
    ("webp", include_bytes!("../../../test/fixtures/alpha.webp")),
    ("avif", include_bytes!("../../../test/fixtures/alpha.avif")),
    ("heic", include_bytes!("../../../test/fixtures/opaque.heic")),
    ("gif", include_bytes!("../../../test/fixtures/opaque.gif")),
    ("tiff", include_bytes!("../../../test/fixtures/alpha.tiff")),
    ("jxl", include_bytes!("../../../test/fixtures/alpha.jxl")),
    ("svg", include_bytes!("../../../test/fixtures/alpha.svg")),
    // The next frame or page reverses the bands. The second page is also
    // marked primary in the collections and half-size in the TIFF.
    (
        "animated avif",
        include_bytes!("../../../test/fixtures/animated.avif"),
    ),
    (
        "animated heic",
        include_bytes!("../../../test/fixtures/animated.heic"),
    ),
    (
        "multiple avif",
        include_bytes!("../../../test/fixtures/multiple.avif"),
    ),
    (
        "multiple heic",
        include_bytes!("../../../test/fixtures/multiple.heic"),
    ),
    (
        "multiple tiff",
        include_bytes!("../../../test/fixtures/multiple.tiff"),
    ),
];

#[tokio::test]
async fn to_jpeg() {
    check_output(ImageFormat::Jpeg, "jpeg", "jpg").await;
}

#[tokio::test]
async fn to_png() {
    check_output(ImageFormat::Png, "png", "png").await;
}

#[tokio::test]
async fn to_webp() {
    check_output(ImageFormat::WebP, "webp", "webp").await;
}

#[tokio::test]
async fn to_avif() {
    check_output(ImageFormat::Avif, "avif", "avif").await;
}

#[tokio::test]
async fn bmp_and_ico_are_raw_only_even_when_the_icon_contains_a_valid_png() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;

    for data in [
        include_bytes!("../../../test/fixtures/opaque.bmp").as_slice(),
        include_bytes!("../../../test/fixtures/alpha.ico"),
    ] {
        let (_, response) = tokio::join!(
            object(&storage, PATH, data.len(), data),
            get(&mut sender, signed(IMAGE))
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.collect().await.unwrap().to_bytes(),
            r#"{"error":"unacceptable_delivery"}"#
        );
        let rejection = logs.take();
        assert_eq!(rejection["reason"], "unsupported_format");
        assert!(rejection.get("input_format").is_none());

        let (_, response) = tokio::join!(
            object(&storage, PATH, data.len(), data),
            get(&mut sender, raw())
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.collect().await.unwrap().to_bytes(), data);
        assert_eq!(logs.take()["operation"], "raw");
    }
}

#[tokio::test]
async fn rejects_svg_without_dimensions_and_unsafe_vectors() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let data = include_bytes!("../../../test/fixtures/alpha.svg");
    let (_, response) = tokio::join!(
        object(&storage, PATH, data.len(), data),
        get(&mut sender, signed(IMAGE))
    );
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

    for element in [
        "<script>alert(1)</script>",
        "<animate attributeName='x' values='0;1'/>",
        "<rect width='8' height='8' onload='alert(1)'/>",
        "<use href='https://example.org/external.svg#x'/>",
        "<image href='file:///private.png'/>",
        "<style>@import url(https://example.org/theme.css);</style>",
        "<rect width='8' height='8' fill='url(https://example.org/a.svg#x)'/>",
    ] {
        let svg =
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'>{element}</svg>");
        let path = "/photos/cGhvdG8uanBn/image/width:16,format:webp";
        let (_, response) = tokio::join!(
            object(&storage, PATH, svg.len(), svg.as_bytes()),
            get(&mut sender, signed(path))
        );
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{element}"
        );
    }
}

async fn check_output(format: ImageFormat, name: &str, extension: &str) {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;

    for &(source, input) in INPUTS {
        let second = if source == "svg" {
            ("height:96,", 192)
        } else {
            ("", 96)
        };
        for (bounds, size) in [("width:48,height:48,", 48), second] {
            let case = format!("{source} -> {name}, {size}px");
            let path = format!("/photos/cGhvdG8uanBn/image/{bounds}format:{name}");
            let request = get(&mut sender, signed(&path));
            tokio::pin!(request);
            let response = tokio::select! {
                response = &mut request => response,
                _socket = object(&storage, PATH, input.len(), input) => request.await,
            };
            assert_eq!(response.status(), StatusCode::OK, "{case}");

            // EXIF orientation 6 turns the JPEG upright before fitting it.
            let (width, height) = if source == "jpeg" {
                (size / 2, size)
            } else {
                (size, size / 2)
            };
            let (head, body) = response.into_parts();
            let data = body.collect().await.unwrap().to_bytes();
            assert_eq!(head.headers[CONTENT_TYPE], format!("image/{name}"));
            assert_eq!(
                head.headers[CONTENT_DISPOSITION],
                format!(r#"inline; filename="photo.{extension}""#)
            );
            assert_eq!(head.headers[CONTENT_LENGTH], data.len().to_string());
            assert_eq!(head.headers["x-result-width"], width.to_string());
            assert_eq!(head.headers["x-result-height"], height.to_string());

            let record = logs.take();
            assert_eq!(
                record["input_format"],
                source.split_whitespace().last().unwrap(),
                "{case}"
            );
            assert_eq!(record["input_bytes"], input.len());
            assert_eq!(record["output_format"], name);
            assert_eq!(record["result_width"], width);
            assert_eq!(record["result_height"], height);
            assert_eq!(record["response_bytes"], data.len());
            assert_eq!(record["queue_ms"], 0.0);
            assert!(record["download_ms"].is_number());
            assert!(record["processing_ms"].is_number());
            assert!(record.get("body_wait_ms").is_none());
            assert!(record.get("storage_reads").is_none());
            logs.assert_empty();

            if format == ImageFormat::WebP {
                let webp = image_webp::WebPDecoder::new(Cursor::new(&data)).unwrap();
                assert!(!webp.is_animated(), "{case}");
            }

            let reader = ImageReader::new(Cursor::new(&data))
                .with_guessed_format()
                .unwrap();
            assert_eq!(reader.format(), Some(format), "{case}");
            let mut decoder = reader.into_decoder().unwrap();
            assert_eq!(decoder.dimensions(), (width, height), "{case}");
            assert!(decoder.exif_metadata().unwrap().is_none(), "{case}");
            assert!(decoder.icc_profile().unwrap().is_none(), "{case}");
            assert!(decoder.xmp_metadata().unwrap().is_none(), "{case}");
            // AVIF's decoder does not expose XMP, and PNG comments aren't XMP.
            for marker in [b"private-fixture-metadata".as_slice(), b"acTL fcTL fdAT"] {
                assert!(!data.windows(marker.len()).any(|s| s == marker), "{case}");
            }

            let pixels = DynamicImage::from_decoder(decoder).unwrap().into_rgba8();
            check_pixels(&pixels, source, format, &case);
        }
    }
}

fn check_pixels(pixels: &RgbaImage, source: &str, format: ImageFormat, case: &str) {
    // Compare the interiors of the reference bands, away from resampling and
    // chroma bleed at the boundaries. Transparent pixels have undefined RGB.
    let bands: &[[u8; 4]] = if source == "jpeg" {
        &[[20, 42, 208, 255], [225, 38, 21, 255]]
    } else if format == ImageFormat::Jpeg || matches!(source, "heic" | "gif") {
        // 50% red over white, then fully transparent over white.
        &[[24, 156, 232, 255], [240, 161, 147, 255], [255; 4]]
    } else {
        &[[24, 156, 232, 255], [225, 68, 40, 128], [0; 4]]
    };
    let tolerance = match (source, format) {
        ("png" | "webp" | "tiff" | "jxl", ImageFormat::Png) => 1,
        // librsvg rounds through premultiplied 8-bit alpha (225 → 223 at 50%).
        ("svg", ImageFormat::Png) => 2,
        _ => 20,
    };
    let band_width = pixels.width() / bands.len() as u32;
    for (x, y, pixel) in pixels.enumerate_pixels() {
        if !(band_width / 3..band_width * 2 / 3).contains(&(x % band_width)) {
            continue;
        }

        let reference = bands[(x / band_width) as usize];
        assert!(
            pixel[3].abs_diff(reference[3]) <= 2,
            "{case} at {x},{y}: {pixel:?} vs {reference:?}"
        );
        if reference[3] != 0 {
            for channel in 0..3 {
                assert!(
                    pixel[channel].abs_diff(reference[channel]) <= tolerance,
                    "{case} at {x},{y}: {pixel:?} vs {reference:?}"
                );
            }
        }
    }
}
