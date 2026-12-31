use super::*;
use image_webp::WebPDecoder;
use std::io::Cursor;
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, advance, pause, resume, sleep};

const OTHER_ALIAS: &str = "/docs/YQ/image/format:webp";
const PATH: &str = "/private-media/photo.jpg";
const INPUT_LIMIT: usize = 32 * 1024 * 1024;

async fn assert_overloaded(response: Response<Body>) {
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[RETRY_AFTER], "2");
    assert_eq!(bytes(response).await, r#"{"error":"overloaded"}"#);
}

async fn decode_webp(response: Response<Incoming>, dimensions: (u32, u32), alpha: bool) -> Vec<u8> {
    assert_eq!(response.status(), StatusCode::OK);
    let (head, body) = response.into_parts();
    let data = body.collect().await.unwrap().to_bytes();
    let (width, height) = dimensions;
    assert_eq!(head.headers[CONTENT_TYPE], "image/webp");
    assert_eq!(head.headers[CONTENT_LENGTH], data.len().to_string());
    assert_eq!(head.headers["x-result-width"], width.to_string());
    assert_eq!(head.headers["x-result-height"], height.to_string());

    let mut decoder = WebPDecoder::new(Cursor::new(data)).unwrap();
    assert_eq!(decoder.dimensions(), dimensions);
    assert!(decoder.is_lossy());
    assert!(!decoder.is_animated());
    assert_eq!(decoder.has_alpha(), alpha);
    assert!(decoder.exif_metadata().unwrap().is_none());
    assert!(decoder.icc_profile().unwrap().is_none());
    assert!(decoder.xmp_metadata().unwrap().is_none());

    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    decoder.read_image(&mut pixels).unwrap();

    pixels
}

#[tokio::test(start_paused = true)]
async fn rejects_excess_requests_immediately_and_expires_waiters_after_ten_seconds() {
    let (server, storage) = origin().await;
    let _active = server.image.hold_slot_for_test().await;
    let mut waiting = std::pin::pin!(server.handle(signed(IMAGE), before_expiry()));
    let start = Instant::now();

    assert!(timeout(Duration::from_secs(9), &mut waiting).await.is_err());
    let excess = server.handle(signed(OTHER_ALIAS), before_expiry()).await;
    assert_overloaded(excess).await;
    assert_eq!(start.elapsed(), Duration::from_secs(9));

    assert_overloaded(waiting.await).await;
    assert_eq!(start.elapsed(), Duration::from_secs(10));

    // The expired request freed its queue slot, but not the active slot.
    let replacement = server.handle(signed(OTHER_ALIAS), before_expiry());
    tokio::select! {
        response = replacement => assert_overloaded(response).await,
        _ = storage.accept() => panic!("queued transformations must not read storage"),
    }
    assert_eq!(start.elapsed(), Duration::from_secs(20));
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_waiter_makes_room_for_another_request() {
    let (server, storage) = origin().await;
    let active = server.image.hold_slot_for_test().await;
    let cancelled = server.handle(signed(IMAGE), before_expiry());
    assert!(timeout(Duration::from_secs(1), cancelled).await.is_err());

    let mut waiting = std::pin::pin!(server.handle(signed(OTHER_ALIAS), before_expiry()));
    assert!(timeout(Duration::from_secs(1), &mut waiting).await.is_err());
    drop(active);
    resume();

    let (_, response) = tokio::join!(
        object(&storage, "/private-docs/a", JPEG.len(), JPEG),
        waiting
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[CONTENT_DISPOSITION],
        r#"inline; filename="a.webp""#
    );
}

#[tokio::test(start_paused = true)]
async fn a_slot_released_at_the_deadline_goes_to_the_next_request() {
    let (server, storage) = origin().await;
    let active = server.image.hold_slot_for_test().await;
    let mut waiting = std::pin::pin!(server.handle(signed(IMAGE), before_expiry()));
    assert!(timeout(Duration::from_secs(9), &mut waiting).await.is_err());

    // Let both the timer and the permit become ready before polling the waiter.
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(active);
    assert_overloaded(waiting.await).await;
    resume();

    let (_, next) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        server.handle(signed(IMAGE), before_expiry())
    );
    assert_eq!(next.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_full_image_queue_does_not_block_raw_or_override_authorization() {
    let (server, storage, logs) = logged_origin().await;
    let _active = server.image.hold_slot_for_test().await;
    let mut sender = h2c(Arc::clone(&server), 65535).await;
    let checks = async {
        let unsigned = Request::get(format!("http://media.example.com{IMAGE}"))
            .body(())
            .unwrap();
        assert_eq!(
            get(&mut sender, unsigned).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get(&mut sender, signed("/unknown/YQ/image/format:webp"))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        let excess = get(&mut sender, signed(IMAGE)).await;
        assert_eq!(excess.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            excess.collect().await.unwrap().to_bytes(),
            r#"{"error":"overloaded"}"#
        );

        assert_eq!(logs.take()["reason"], "forbidden");
        assert_eq!(logs.take()["reason"], "not_found");
        let record = logs.take();
        assert_eq!(record["reason"], "queue_full");
        assert_eq!(record["queue_ms"], 0.0);
        assert!(record.get("download_ms").is_none());
        assert!(record.get("processing_ms").is_none());

        let (_, response) = tokio::join!(
            object(&storage, PATH, JPEG.len(), JPEG),
            get(&mut sender, raw())
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.collect().await.unwrap().to_bytes(), JPEG);
    };

    tokio::select! {
        biased;
        _ = server.handle(signed(IMAGE), before_expiry()) => panic!("expected a queued request"),
        _ = checks => (),
    }
}

#[tokio::test]
async fn h2c_serves_the_oriented_webp_with_its_actual_dimensions_and_length() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    // jpegtran -copy all -progressive -restart 1 oriented.jpg > progressive.jpg
    let progressive = include_bytes!("../../../test/fixtures/progressive.jpg");
    let request = signed("/photos/cGhvdG8uanBn/image/width:32,height:48,format:webp");
    let (_, response) = tokio::join!(
        object(&storage, PATH, progressive.len(), progressive),
        get(&mut sender, request)
    );
    let headers = response.headers();
    assert_eq!(
        headers[CONTENT_DISPOSITION],
        r#"inline; filename="photo.webp""#
    );
    assert_eq!(headers[CACHE_CONTROL], "private, no-store");
    assert_eq!(headers[VARY], "Origin");
    assert_eq!(headers[X_CONTENT_TYPE_OPTIONS], "nosniff");

    // EXIF orientation 6 puts blue on the left and red on the right. Compare
    // with the decoded JPEG away from the color boundary, allowing lossy drift.
    let pixels = decode_webp(response, (24, 48), false).await;
    let (pixels, _) = pixels.as_chunks::<3>();
    let (rows, _) = pixels.as_chunks::<24>();
    for row in rows {
        for (rgb, reference) in [(row[6], [20, 42, 208]), (row[18], [225, 38, 21])] {
            assert!(
                rgb.into_iter()
                    .zip(reference)
                    .all(|(a, b)| a.abs_diff(b) <= 20),
                "{rgb:?} vs {reference:?}"
            );
        }
    }
}

#[tokio::test]
async fn h2c_reencodes_png_and_webp_preserving_transparency_and_orientation() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;

    // The WebPs encode the same three bands as the PNGs. EXIF orientation 6
    // turns the bands horizontal in the indexed PNG and the lossy WebP.
    let rgba = include_bytes!("../../../test/fixtures/alpha.png");
    let palette = include_bytes!("../../../test/fixtures/palette.png");
    let lossless = include_bytes!("../../../test/fixtures/alpha.webp");
    let oriented = include_bytes!("../../../test/fixtures/oriented.webp");

    // Even without resizing, the lossless WebP must become a lossy WebP.
    let mut source = WebPDecoder::new(Cursor::new(lossless)).unwrap();
    assert!(!source.is_lossy());
    assert_eq!(source.dimensions(), (96, 48));

    for (input, path, dimensions, samples) in [
        (
            rgba.as_slice(),
            "/photos/cGhvdG8uanBn/image/width:48,format:webp",
            (48, 24),
            [(8, 12), (24, 12), (40, 12)],
        ),
        (
            palette.as_slice(),
            IMAGE,
            (16, 48),
            [(8, 8), (8, 24), (8, 40)],
        ),
        (
            lossless.as_slice(),
            IMAGE,
            (96, 48),
            [(16, 24), (48, 24), (80, 24)],
        ),
        (
            oriented.as_slice(),
            "/photos/cGhvdG8uanBn/image/width:12,format:webp",
            (12, 36),
            [(6, 6), (6, 18), (6, 30)],
        ),
    ] {
        // Neither the .jpg name nor the storage Content-Type selects the decoder.
        let (_, response) = tokio::join!(
            object(&storage, PATH, input.len(), input),
            get(&mut sender, signed(path))
        );
        let pixels = decode_webp(response, dimensions, true).await;
        let (pixels, _) = pixels.as_chunks::<4>();
        let (width, _) = dimensions;
        let [opaque, translucent, transparent] =
            samples.map(|(x, y)| pixels[y * width as usize + x]);
        assert_eq!(opaque[3], 255);
        assert!(translucent[3].abs_diff(128) <= 1);
        assert_eq!(transparent[3], 0);
        for (pixel, reference) in [(opaque, [24, 156, 232]), (translucent, [225, 68, 40])] {
            assert!(
                pixel
                    .into_iter()
                    .zip(reference)
                    .all(|(a, b)| a.abs_diff(b) <= 20),
                "{pixel:?} vs {reference:?}"
            );
        }
    }
}

#[tokio::test]
async fn h2c_fits_only_the_first_frame_and_returns_a_static_webp() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let webp = include_bytes!("../../../test/fixtures/animated.webp");
    assert_eq!(WebPDecoder::new(Cursor::new(webp)).unwrap().num_frames(), 2);

    // Each animation starts with a solid blue frame followed by red.
    for input in [
        webp.as_slice(),
        include_bytes!("../../../test/fixtures/animated.png"),
        include_bytes!("../../../test/fixtures/animated.gif"),
        include_bytes!("../../../test/fixtures/animated.jxl"),
    ] {
        for (path, size) in [
            (IMAGE, (16, 8)),
            ("/photos/cGhvdG8uanBn/image/width:8,format:webp", (8, 4)),
        ] {
            let (_, response) = tokio::join!(
                object(&storage, PATH, input.len(), input),
                get(&mut sender, signed(path))
            );
            let pixels = decode_webp(response, size, false).await;
            let (pixels, _) = pixels.as_chunks::<3>();
            for pixel in pixels {
                assert!(
                    pixel
                        .iter()
                        .zip([24, 156, 232])
                        .all(|(v, expected)| v.abs_diff(expected) <= 8),
                    "{pixel:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn raw_preserves_all_frames_and_pages() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    for (input, mime) in [
        (
            include_bytes!("../../../test/fixtures/animated.png").as_slice(),
            "image/png",
        ),
        (
            include_bytes!("../../../test/fixtures/animated.webp").as_slice(),
            "image/webp",
        ),
        (
            include_bytes!("../../../test/fixtures/animated.gif").as_slice(),
            "image/gif",
        ),
        (
            include_bytes!("../../../test/fixtures/animated.avif").as_slice(),
            "image/avif",
        ),
        (
            include_bytes!("../../../test/fixtures/multiple.tiff").as_slice(),
            "image/tiff",
        ),
    ] {
        let (_, response) = tokio::join!(
            object(&storage, PATH, input.len(), input),
            get(&mut sender, raw())
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], mime);
        assert_eq!(response.collect().await.unwrap().to_bytes(), input);
    }
}

#[tokio::test]
async fn rejects_invalid_images_and_oversized_results_without_returning_raw() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let wide = include_bytes!("../../../test/fixtures/wide.jpg");
    let multiple = [JPEG, JPEG].concat();
    let truncated_scan = [&JPEG[..JPEG.len() - 20], b"\xff\xd9"].concat();

    // Advertise one more row than the PNG contains, with a valid IHDR checksum.
    let mut missing_row = include_bytes!("../../../test/fixtures/alpha.png").to_vec();
    missing_row[20..24].copy_from_slice(&49_u32.to_be_bytes());
    let crc = crc32fast::hash(&missing_row[12..29]);
    missing_row[29..33].copy_from_slice(&crc.to_be_bytes());

    for data in [
        b"not an image".as_slice(),
        &JPEG[..128],
        &truncated_scan,
        &multiple,
        &missing_row,
        wide,
    ] {
        let (_, response) = tokio::join!(
            object(&storage, PATH, data.len(), data),
            get(&mut sender, signed(IMAGE))
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert!(!response.headers().contains_key("x-result-width"));
        assert_eq!(
            response.collect().await.unwrap().to_bytes(),
            r#"{"error":"unacceptable_delivery"}"#
        );

        let record = logs.take();
        assert_eq!(record["input_bytes"], data.len());
        assert_eq!(record["output_format"], "webp");
        assert!(record["processing_ms"].is_number());
        assert!(record.get("result_width").is_none());
        assert!(record.get("result_height").is_none());
        if data == wide {
            assert_eq!(record["reason"], "image_limit_exceeded");
        } else if data == b"not an image" {
            assert_eq!(record["reason"], "unsupported_format");
        } else {
            // A malformed image can fail in the loader or during lazy evaluation.
            assert!(matches!(
                record["reason"].as_str(),
                Some("invalid_image" | "processing_failure")
            ));
        }
    }
}

#[tokio::test]
async fn rejects_empty_and_oversized_images_from_headers_alone() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;

    for size in [0, INPUT_LIMIT + 1] {
        // An oversized object must be rejected even if GCS never sends its body.
        let (_socket, response) = tokio::join!(
            object(&storage, PATH, size, &[]),
            timeout(Duration::from_secs(3), get(&mut sender, signed(IMAGE)))
        );
        let response = response.expect("expected rejection from object size");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            response.collect().await.unwrap().to_bytes(),
            r#"{"error":"unacceptable_delivery"}"#
        );

        let record = logs.take();
        assert!(record["download_ms"].is_number());
        assert!(record.get("processing_ms").is_none());
        assert!(record.get("input_format").is_none());
        if size == 0 {
            assert_eq!(record["reason"], "invalid_image");
            assert_eq!(record["input_bytes"], 0);
        } else {
            assert_eq!(record["reason"], "input_too_large");
            assert!(record.get("input_bytes").is_none());
        }
    }
}

#[tokio::test]
async fn accepts_the_full_input_limit_and_ignores_range_and_raw_validators() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let mut request =
        signed("/photos/cGhvdG8uanBn/image/width:320,format:webp,disposition:attachment");
    request
        .headers_mut()
        .insert("range", HeaderValue::from_static("bytes=0-1"));
    request
        .headers_mut()
        .insert("if-none-match", HeaderValue::from_static("*"));

    let send = async {
        // Fill the JPEG with ignored APP5 segments, keeping the image itself small.
        let mut socket = object(&storage, PATH, INPUT_LIMIT, &JPEG[..2]).await;
        let mut segment = [0; 65536];
        segment[..2].copy_from_slice(&[0xff, 0xe5]);
        let mut remaining = INPUT_LIMIT - JPEG.len();
        while remaining > 0 {
            let length = remaining.min(segment.len());
            segment[2..4].copy_from_slice(&((length - 2) as u16).to_be_bytes());
            socket.write_all(&segment[..length]).await.unwrap();
            remaining -= length;
        }

        socket.write_all(&JPEG[2..]).await.unwrap();
    };
    let (_, response) = tokio::join!(send, get(&mut sender, request));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[CONTENT_DISPOSITION],
        r#"attachment; filename="photo.webp""#
    );
    assert_eq!(response.headers()["x-result-width"], "48");
    assert_eq!(response.headers()["x-result-height"], "96");
    assert!(!response.headers().contains_key("accept-ranges"));
    assert!(!response.headers().contains_key(CONTENT_RANGE));
    assert!(!response.headers().contains_key(ETAG));
    assert!(!response.headers().contains_key(LAST_MODIFIED));
    decode_webp(response, (48, 96), false).await;
}

#[tokio::test]
async fn truncated_image_downloads_fail_before_headers_and_release_the_slot() {
    let (server, storage) = origin().await;
    let truncate = async {
        drop(object(&storage, PATH, JPEG.len(), &JPEG[..16]).await);
    };
    let (_, response) = tokio::join!(truncate, server.handle(signed(IMAGE), before_expiry()));
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(bytes(response).await, r#"{"error":"storage_failure"}"#);

    let (_, next) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        server.handle(signed(IMAGE), before_expiry())
    );
    assert_eq!(next.status(), StatusCode::OK);
}

#[tokio::test]
async fn cancelling_an_image_request_aborts_the_download_and_releases_its_slot() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;

    // Dropping the HTTP/2 request before response headers resets its stream.
    let mut socket = tokio::select! {
        socket = async {
            let socket = object(&storage, PATH, JPEG.len(), &JPEG[..16]).await;
            pause();
            advance(Duration::from_secs(2)).await;
            resume();

            socket
        } => socket,
        _ = get(&mut sender, signed(IMAGE)) => panic!("expected an incomplete download"),
    };
    let closed = timeout(Duration::from_secs(3), socket.read_u8())
        .await
        .unwrap();
    assert!(matches!(
        closed.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));

    let cancelled = logs.take();
    assert_eq!(cancelled["operation"], "image");
    assert_eq!(cancelled["outcome"], "cancelled");
    assert_eq!(cancelled["severity"], "INFO");
    assert_eq!(cancelled["response_bytes"], 0);
    assert!(cancelled["download_ms"].as_f64().unwrap() >= 2000.0);
    assert!(cancelled.get("input_bytes").is_none());
    assert!(cancelled.get("processing_ms").is_none());
    assert!(cancelled["httpRequest"].get("status").is_none());
    assert!(cancelled.get("headers_ms").is_none());
    assert!(cancelled.get("write_wait_ms").is_none());

    let (_, next) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        get(&mut sender, signed(IMAGE))
    );
    assert_eq!(next.status(), StatusCode::OK);
    let output = next.collect().await.unwrap().to_bytes();
    let completed = logs.take();
    assert_eq!(completed["operation"], "image");
    assert_eq!(completed["outcome"], "completed");
    assert_eq!(completed["response_bytes"], output.len());
    logs.assert_empty();
}

#[tokio::test]
async fn the_last_slice_of_the_encoded_buffer_owns_the_transformation_slot() {
    let (server, storage) = origin().await;
    let (_, response) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        server.handle(signed(IMAGE), before_expiry())
    );
    assert_eq!(response.status(), StatusCode::OK);

    let mut body = response.into_body();
    let data = body.frame().await.unwrap().unwrap().into_data().unwrap();
    let slice = data.slice(..1);
    drop(data);
    drop(body);

    pause();
    assert!(
        timeout(Duration::from_secs(1), server.image.hold_slot_for_test())
            .await
            .is_err()
    );
    drop(slice);
    let _next = server.image.hold_slot_for_test().await;
}

#[tokio::test]
async fn cancelling_an_image_write_frees_the_slot_without_waiting_for_the_deadline() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(Arc::clone(&server), 0).await;
    let (_, response) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        get(&mut sender, signed(IMAGE))
    );
    assert_eq!(response.status(), StatusCode::OK);

    pause();
    assert!(
        timeout(Duration::from_secs(1), server.image.hold_slot_for_test())
            .await
            .is_err()
    );
    drop(response);
    let _next = timeout(Duration::from_secs(1), server.image.hold_slot_for_test())
        .await
        .unwrap();

    let record = logs.take();
    assert_eq!(record["outcome"], "cancelled");
    assert_eq!(record["httpRequest"]["status"], 200);
    assert_eq!(record["response_bytes"], 0);
    assert!(record["write_wait_ms"].as_f64().unwrap() >= 1000.0);
    logs.assert_empty();
}

#[tokio::test(start_paused = true)]
async fn h2c_writes_use_the_deadline_from_admission_not_queue_entry_or_write_progress() {
    let (server, storage, logs) = logged_origin().await;
    let active = server.image.hold_slot_for_test().await;
    let mut sender = h2c(Arc::clone(&server), 8).await;
    let send = async {
        // Queue time is excluded, but the download spends nine seconds of the budget.
        sleep(Duration::from_secs(8)).await;
        resume();
        drop(active);
        let mut socket = object(&storage, PATH, JPEG.len(), &JPEG[..16]).await;
        pause();
        advance(Duration::from_secs(9)).await;
        resume();
        socket.write_all(&JPEG[16..]).await.unwrap();
    };
    let (_, response) = tokio::join!(send, get(&mut sender, signed(IMAGE)));
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    // Consuming a frame reopens the window. Both partial writes are within
    // the 30-second budget, but neither starts another 30 seconds.
    pause();
    sleep(Duration::from_secs(10)).await;
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(&first[..4], b"RIFF");
    sleep(Duration::from_secs(9)).await;
    let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(&second[..4], b"WEBP");

    sleep(Duration::from_secs(3)).await;
    assert!(body.collect().await.is_err());

    let record = logs.take();
    assert_eq!(record["operation"], "image");
    assert_eq!(record["outcome"], "interrupted");
    assert_eq!(record["reason"], "transformation_deadline");
    assert_eq!(record["httpRequest"]["status"], 200);
    assert_eq!(record["response_bytes"], 24);
    assert_eq!(record["input_format"], "jpeg");
    assert_eq!(record["output_format"], "webp");
    let queue = record["queue_ms"].as_f64().unwrap();
    let download = record["download_ms"].as_f64().unwrap();
    let processing = record["processing_ms"].as_f64().unwrap();
    assert!(queue >= 8000.0);
    assert!(download >= 9000.0);
    assert!(record["headers_ms"].as_f64().unwrap() >= queue + download + processing);
    assert!(record["write_wait_ms"].as_f64().unwrap() >= 20_000.0);
    logs.assert_empty();

    let _next = server.image.hold_slot_for_test().await;
    let head = Request::head(RAW).body(()).unwrap();
    assert_eq!(
        get(&mut sender, head).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn the_download_deadline_includes_time_spent_waiting_for_storage_headers() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let start = Instant::now();
    let mut request = std::pin::pin!(get(&mut sender, signed(IMAGE)));
    let mut socket = tokio::select! {
        socket = accept(&storage, PATH) => socket,
        _ = &mut request => panic!("expected an image download"),
    };

    pause();
    advance(Duration::from_secs(10)).await;
    resume();
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-goog-generation: 42\r\nLast-Modified: {DATE}\r\n\r\na"
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(25), &mut request)
            .await
            .is_err()
    );

    // Only 20 seconds remain, even though GCS read inactivity allows 30 seconds.
    pause();
    let response = request.await;
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        response.collect().await.unwrap().to_bytes(),
        r#"{"error":"timeout"}"#
    );
    assert_eq!(start.elapsed().as_secs(), 30);

    let record = logs.take();
    assert_eq!(record["reason"], "transformation_deadline");
    assert!(record["download_ms"].as_f64().unwrap() >= 29_999.0);
    assert!(record.get("input_bytes").is_none());
    assert!(record.get("processing_ms").is_none());
    logs.assert_empty();
}
