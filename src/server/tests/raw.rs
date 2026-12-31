use super::*;
use tokio::io::AsyncReadExt;
use tokio::time::{pause, resume, sleep};

#[tokio::test]
async fn raw_slot_is_owned_by_the_body_until_eof_or_drop() {
    let (server, storage) = origin().await;
    for finish in [false, true] {
        let (_, response) = tokio::join!(
            object(&storage, "/private-media/photo.jpg", JPEG.len(), JPEG),
            server.handle(raw(), before_expiry())
        );
        assert_eq!(response.status(), StatusCode::OK);

        let excess = server.handle(signed("/docs/YQ/raw"), before_expiry()).await;
        assert_eq!(excess.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(excess.headers()[RETRY_AFTER], "2");
        assert_eq!(excess.headers()[CACHE_CONTROL], "private, no-store");
        assert_eq!(bytes(excess).await, r#"{"error":"overloaded"}"#);

        let (_, image) = tokio::join!(
            object(&storage, "/private-media/a", JPEG.len(), JPEG),
            server.handle(signed("/photos/YQ/image/format:webp"), before_expiry())
        );
        assert_eq!(image.status(), StatusCode::OK);
        assert!(!image.headers().contains_key(RETRY_AFTER));

        for (path, expected) in [
            ("/unknown/YQ/raw", StatusCode::NOT_FOUND),
            ("/photos//raw", StatusCode::BAD_REQUEST),
        ] {
            let other = server.handle(signed(path), before_expiry()).await;
            assert_eq!(other.status(), expected);
            assert!(!other.headers().contains_key(RETRY_AFTER));
        }

        if finish {
            let mut body = response.into_body();
            assert_eq!(
                body.frame().await.unwrap().unwrap().into_data().unwrap(),
                JPEG
            );
            assert!(body.frame().await.is_none());
            let result = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
            assert_eq!(result.status(), StatusCode::NOT_FOUND);
        } else {
            drop(response);
        }
    }
}

#[tokio::test]
async fn h2c_streams_before_eof_and_preserves_a_fragmented_prefix_and_tail() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let data: Vec<_> = (0..100_000).map(|i| (i % 251) as u8).collect();
    let write = async {
        let mut socket = object(&storage, "/private-docs/a", data.len(), &data[..10]).await;
        tokio::task::yield_now().await;
        socket.write_all(&data[10..8192]).await.unwrap();

        socket
    };
    let (mut socket, response) = tokio::join!(
        write,
        get(&mut sender, signed("/docs/YQ/raw/disposition:attachment"))
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_LENGTH], "100000");
    assert!(
        response.headers()[CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );

    let mut body = response.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first, &data[..first.len()]);
    let (_, rest) = tokio::join!(socket.write_all(&data[8192..]), body.collect());
    assert_eq!(rest.unwrap().to_bytes(), &data[first.len()..]);
}

#[tokio::test]
async fn h2c_streams_more_than_32_mib_without_buffering_the_whole_file() {
    const SIZE: usize = 32 * 1024 * 1024 + 37;
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let send = async {
        let mut socket = object(&storage, "/private-docs/a", SIZE, &[]).await;
        let block: Vec<u8> = (0..65536).map(|i| i as u8).collect();
        for _ in 0..SIZE / block.len() {
            socket.write_all(&block).await.unwrap();
        }

        socket
            .write_all(&block[..SIZE % block.len()])
            .await
            .unwrap();
    };
    let receive = async {
        let response = get(&mut sender, signed("/docs/YQ/raw")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_LENGTH], SIZE.to_string());
        let mut body = response.into_body();
        let mut offset = 0;
        while let Some(frame) = body.frame().await {
            let data = frame.unwrap().into_data().unwrap();
            assert!(
                data.iter()
                    .enumerate()
                    .all(|(i, &b)| b == (offset + i) as u8)
            );
            offset += data.len();
        }

        assert_eq!(offset, SIZE);
    };

    tokio::join!(send, receive);
}

#[tokio::test]
async fn h2c_flow_control_stops_downloads_and_reset_releases_capacity() {
    let (server, storage) = origin().await;
    let mut sender = h2c(Arc::clone(&server), 0).await;
    let (mut socket, response) = tokio::join!(
        object(
            &storage,
            "/private-media/photo.jpg",
            32 * 1024 * 1024,
            &[1; 4096]
        ),
        get(&mut sender, raw())
    );
    assert_eq!(response.status(), StatusCode::OK);

    // With no outbound window, a producer draining the whole GCS object would
    // let this write complete. A pull-based body stalls after bounded buffering.
    let block = [2; 65536];
    let send_all = async {
        for _ in 0..511 {
            socket.write_all(&block).await.unwrap();
        }
    };
    assert!(timeout(Duration::from_millis(150), send_all).await.is_err());
    let excess = server.handle(raw(), before_expiry()).await;
    assert_eq!(excess.status(), StatusCode::SERVICE_UNAVAILABLE);

    drop(response);
    let mut byte = [0];
    let closed = timeout(Duration::from_secs(3), socket.read(&mut byte))
        .await
        .unwrap();
    match closed {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected upstream disconnect, got {other:?}"),
    }

    let result = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn h2c_zero_window_times_out_only_the_stalled_stream_and_frees_the_slot() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(Arc::clone(&server), 0).await;
    let (mut socket, response) = tokio::join!(
        object(&storage, "/private-media/photo.jpg", 8192, &[1; 4096]),
        get(&mut sender, raw())
    );
    assert_eq!(response.status(), StatusCode::OK);

    pause();
    sleep(Duration::from_secs(29)).await;
    let busy = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Other stream activity must neither reset the timer nor get disconnected.
    let head = || {
        Request::head(RAW)
            .header(
                "traceparent",
                "00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-00",
            )
            .body(())
            .unwrap()
    };
    assert_eq!(
        get(&mut sender, head()).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let result = timeout(Duration::from_secs(2), response.collect())
        .await
        .unwrap();
    assert!(result.is_err());
    resume();

    let rejected = logs.take();
    assert_eq!(rejected["httpRequest"]["requestMethod"], "HEAD");
    assert_eq!(rejected["httpRequest"]["status"], 405);
    assert_eq!(rejected["response_bytes"], 0);
    assert_eq!(rejected["write_wait_ms"], 0.0);
    assert_eq!(rejected["reason"], "method_not_allowed");
    assert_eq!(
        rejected["logging.googleapis.com/trace"],
        "105445aa7843bc8bf206b12000100000"
    );
    assert_eq!(rejected["logging.googleapis.com/trace_sampled"], false);

    let stalled = logs.take();
    assert!(stalled.get("logging.googleapis.com/trace").is_none());
    assert_eq!(stalled["httpRequest"]["status"], 200);
    assert_eq!(stalled["outcome"], "interrupted");
    assert_eq!(stalled["reason"], "write_timeout");
    assert_eq!(stalled["response_bytes"], 0);
    assert!(stalled["write_wait_ms"].as_f64().unwrap() >= 29_999.0);
    assert_eq!(stalled["body_wait_ms"], 0.0);
    assert_eq!(stalled["storage_reads"], 1);
    logs.assert_empty();

    let closed = timeout(Duration::from_secs(3), socket.read_u8())
        .await
        .unwrap();
    assert_eq!(
        closed.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    let available = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(available.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        get(&mut sender, head()).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn h2c_progress_within_one_chunk_renews_the_timeout_without_timing_storage() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(Arc::clone(&server), 1024).await;
    let (mut socket, response) = tokio::join!(
        object(&storage, "/private-media/photo.jpg", 4097, &[1; 4096]),
        get(&mut sender, raw())
    );
    let mut body = response.into_body();

    // Consuming a frame reopens the window. The same 4 KiB prefix takes a
    // minute to write, but no individual wait reaches 30 seconds.
    pause();
    for _ in 0..3 {
        sleep(Duration::from_secs(20)).await;
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(frame, &[1; 1024][..]);
        let busy = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    resume();

    socket.write_all(&[2]).await.unwrap();
    let tail = body.collect().await.unwrap().to_bytes();
    assert_eq!(tail.len(), 1025);
    assert_eq!(&tail[..1024], &[1; 1024]);
    assert_eq!(tail[1024], 2);

    let record = logs.take();
    assert_eq!(record["outcome"], "completed");
    assert_eq!(record["response_bytes"], 4097);
    assert!(record["write_wait_ms"].as_f64().unwrap() >= 60_000.0);
    assert!(record["body_wait_ms"].as_f64().unwrap() < 1000.0);
    logs.assert_empty();
}

#[tokio::test]
async fn h2c_reset_cancels_an_in_flight_storage_read() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(Arc::clone(&server), 65535).await;
    let (mut socket, response) = tokio::join!(
        object(&storage, "/private-media/photo.jpg", 8192, &[1; 4096]),
        get(&mut sender, raw())
    );
    let mut body = response.into_body();
    assert_eq!(
        body.frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap()
            .len(),
        4096
    );
    pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    resume();
    drop(body);

    let closed = timeout(Duration::from_secs(3), socket.read_u8())
        .await
        .unwrap();
    assert_eq!(
        closed.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    let available = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(available.status(), StatusCode::NOT_FOUND);

    let record = logs.take();
    assert_eq!(record["httpRequest"]["status"], 200);
    assert_eq!(record["outcome"], "cancelled");
    assert_eq!(record["reason"], "peer_reset");
    assert!(record["body_wait_ms"].as_f64().unwrap() >= 3000.0);
    assert_eq!(record["response_bytes"], 4096);
    logs.assert_empty();
}

#[tokio::test]
async fn interrupted_prefix_read_is_an_error_before_headers_are_sent() {
    let (server, storage) = origin().await;
    let truncate = async {
        drop(object(&storage, "/private-media/photo.jpg", 8192, JPEG).await);
    };
    let (_, response) = tokio::join!(truncate, server.handle(raw(), before_expiry()));

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(bytes(response).await, r#"{"error":"storage_failure"}"#);
}

#[tokio::test]
async fn interrupted_stream_fails_without_an_error_trailer_and_releases_capacity() {
    let (server, storage) = origin().await;
    let (socket, response) = tokio::join!(
        object(&storage, "/private-media/photo.jpg", 8192, &[1; 4096]),
        server.handle(raw(), before_expiry())
    );
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    assert_eq!(
        body.frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap()
            .len(),
        4096
    );

    drop(socket);
    assert_eq!(
        body.frame().await.unwrap().unwrap_err(),
        gcs::Error::Upstream
    );
    assert!(body.frame().await.is_none());
    let result = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn empty_files_and_unacceptable_inline_requests_do_not_leak_slots() {
    let (server, storage) = origin().await;
    for (path, status) in [
        (
            "/docs/YQ/raw/disposition:inline",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("/docs/YQ/raw", StatusCode::OK),
    ] {
        let (_, response) = tokio::join!(
            object(&storage, "/private-docs/a", 0, b""),
            server.handle(signed(path), before_expiry())
        );
        assert_eq!(response.status(), status);
        if status.is_success() {
            assert_eq!(response.headers()[CONTENT_TYPE], "application/octet-stream");
            assert_eq!(response.headers()[CONTENT_LENGTH], "0");
            assert!(bytes(response).await.is_empty());
        }
    }
}
