use super::*;
use hyper::header::{ACCEPT_RANGES, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, RANGE};
use std::ops::Range;

const PATH: &str = "/private-media/photo.jpg";
const PINNED: &str = "/private-media/photo.jpg?generation=42";
const PREFIX_RANGE: &str = "bytes=0-4095";
const LATER: &str = "Thu, 02 Jan 2025 00:00:00 GMT";
const EARLIER: &str = "Tue, 31 Dec 2024 00:00:00 GMT";

fn file() -> Vec<u8> {
    let mut data: Vec<_> = (0..10_000).map(|i| (i % 251) as u8).collect();
    data[..JPEG.len()].copy_from_slice(JPEG);

    data
}

fn ranged(value: &str) -> Request<()> {
    let mut request = raw();
    request.headers_mut().insert(RANGE, value.parse().unwrap());

    request
}

async fn partial(
    storage: &TcpListener,
    path: &str,
    requested: &str,
    data: &[u8],
    span: Range<usize>,
    generation: u64,
) {
    let mut socket = accept_read(storage, path, Some(requested)).await;
    let headers = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nx-goog-generation: {generation}\r\nLast-Modified: {DATE}\r\nConnection: close\r\n\r\n",
        span.start,
        span.end - 1,
        data.len(),
        span.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(&data[span]).await.unwrap();
}

async fn prefix(storage: &TcpListener, data: &[u8]) {
    partial(
        storage,
        PATH,
        PREFIX_RANGE,
        data,
        0..data.len().min(4096),
        42,
    )
    .await;
}

async fn validators(server: &Server, storage: &TcpListener, data: &[u8]) -> HeaderValue {
    let (_, response) = tokio::join!(
        object(storage, PATH, data.len(), data),
        server.handle(raw(), before_expiry())
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ACCEPT_RANGES], "bytes");
    assert!(!response.headers().contains_key(CONTENT_RANGE));

    response.headers()[ETAG].clone()
}

#[tokio::test]
async fn h2c_selects_exact_bytes_and_uses_the_same_validators_and_media_type() {
    let (server, storage, logs) = logged_origin().await;
    let data = file();
    let tag = validators(&server, &storage, &data).await;
    let mut sender = h2c(server, 65535).await;

    for (range, span) in [
        ("bytes=0-0", 0..1),
        ("bytes=1-4", 1..5),
        ("bytes=0-4095", 0..4096),
        ("bytes=0-5000", 0..5001),
        ("bytes=4095-4095", 4095..4096),
        ("bytes=4095-4096", 4095..4097),
        ("bytes=4094-4097", 4094..4098),
        ("bytes=6000-", 6000..10000),
        ("bytes=9998-11000", 9998..10000),
        ("bytes=-17", 9983..10000),
        ("bytes=-10001", 0..10000),
        ("bytes=0-", 0..10000),
    ] {
        let mut reads = 1;
        let send = async {
            match range {
                "bytes=0-" => {
                    object(&storage, PATH, data.len(), &data).await;
                }
                "bytes=0-5000" => partial(&storage, PATH, range, &data, span.clone(), 42).await,
                _ => {
                    prefix(&storage, &data).await;
                    if span.end > 4096 {
                        reads += 1;
                        partial(&storage, PINNED, range, &data, span.clone(), 42).await;
                    }
                }
            }
        };
        let (_, response) = tokio::join!(send, get(&mut sender, ranged(range)));
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(response.headers()[ACCEPT_RANGES], "bytes");
        assert_eq!(
            response.headers()[CONTENT_RANGE],
            format!("bytes {}-{}/10000", span.start, span.end - 1)
        );
        assert_eq!(response.headers()[CONTENT_LENGTH], span.len().to_string());
        assert_eq!(response.headers()[CONTENT_TYPE], "image/jpeg");
        assert_eq!(response.headers()[ETAG], tag);
        assert_eq!(response.headers()[LAST_MODIFIED], DATE);
        let bytes = response.collect().await.unwrap().to_bytes();
        assert_eq!(bytes, &data[span]);

        let record = logs.take();
        assert_eq!(record["storage_reads"], reads, "{range}");
        assert_eq!(record["httpRequest"]["status"], 206);
        assert_eq!(record["outcome"], "completed");
        assert_eq!(record["response_bytes"], bytes.len());
        logs.assert_empty();
    }
}

#[tokio::test]
async fn multiple_or_malformed_ranges_are_ignored() {
    let (server, storage) = origin().await;
    let mut duplicate = ranged("bytes=0-9");
    duplicate
        .headers_mut()
        .append(RANGE, HeaderValue::from_static("bytes=12-19"));

    for request in [
        duplicate,
        ranged("bytes=0-1,4-6"),
        ranged("bytes=5-2"),
        ranged("invalid"),
    ] {
        let (_, response) = tokio::join!(
            object(&storage, PATH, JPEG.len(), JPEG),
            server.handle(request, before_expiry())
        );
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(CONTENT_RANGE));
        assert_eq!(bytes(response).await, JPEG);
    }
}

#[tokio::test]
async fn h2c_revalidation_does_not_wait_for_object_bytes_unless_inline_is_required() {
    let (server, storage, logs) = logged_origin().await;
    let tag = validators(&server, &storage, JPEG).await;
    let mut sender = h2c(server, 65535).await;

    let mut automatic = raw();
    automatic.headers_mut().insert(IF_NONE_MATCH, tag.clone());
    let mut attachment = signed("/photos/cGhvdG8uanBn/raw/disposition:attachment");
    attachment
        .headers_mut()
        .insert(IF_MODIFIED_SINCE, HeaderValue::from_static(DATE));

    for request in [automatic, attachment] {
        // Keep the storage socket open after sending only the response headers.
        let (_socket, response) = tokio::join!(
            object(&storage, PATH, JPEG.len(), &[]),
            timeout(Duration::from_secs(3), get(&mut sender, request))
        );
        let response = response.expect("304 should not wait for the object body");
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()[ETAG], tag);
        assert!(response.collect().await.unwrap().to_bytes().is_empty());

        let record = logs.take();
        assert_eq!(record["httpRequest"]["status"], 304);
        assert_eq!(record["storage_reads"], 1);
        assert!(record.get("body_wait_ms").is_none());
        assert_eq!(record["outcome"], "completed");
        assert_eq!(record["response_bytes"], 0);
        logs.assert_empty();
    }

    let mut inline = signed("/photos/cGhvdG8uanBn/raw/disposition:inline");
    inline.headers_mut().insert(IF_NONE_MATCH, tag);
    let (_, response) = tokio::join!(
        object(&storage, PATH, JPEG.len(), JPEG),
        get(&mut sender, inline)
    );
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn h2c_preconditions_take_precedence_over_an_unsatisfiable_range() {
    let (server, storage) = origin().await;
    let tag = validators(&server, &storage, JPEG).await;
    let mut sender = h2c(server, 65535).await;
    let weak_list = format!(r#""other,tag", W/{}"#, tag.to_str().unwrap());

    for (name, value) in [
        (IF_NONE_MATCH, "*"),
        (IF_NONE_MATCH, tag.to_str().unwrap()),
        (IF_NONE_MATCH, weak_list.as_str()),
        (IF_MODIFIED_SINCE, DATE),
        (IF_MODIFIED_SINCE, LATER),
    ] {
        let mut request = ranged("bytes=10000-");
        request.headers_mut().insert(name, value.parse().unwrap());
        let (_, response) = tokio::join!(prefix(&storage, JPEG), get(&mut sender, request));
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()[ETAG], tag);
        assert_eq!(response.headers()[LAST_MODIFIED], DATE);
        assert_eq!(response.headers()[VARY], "Origin");
        assert!(!response.headers().contains_key(CONTENT_RANGE));
        assert!(!response.headers().contains_key(CONTENT_LENGTH));
        assert!(response.collect().await.unwrap().to_bytes().is_empty());
    }
}

#[tokio::test]
async fn if_none_match_suppresses_dates_and_matches_across_header_fields() {
    let (server, storage) = origin().await;
    let tag = validators(&server, &storage, JPEG).await;
    for (since, tags, expected) in [
        (LATER, vec!["\"stale\""], 200),
        (EARLIER, vec!["\"stale\"", tag.to_str().unwrap()], 304),
        (EARLIER, vec![], 200),
        ("not a date", vec![], 200),
        (DATE, vec![], 304),
    ] {
        let mut request = raw();
        request
            .headers_mut()
            .insert(IF_MODIFIED_SINCE, since.parse().unwrap());
        for value in tags {
            request
                .headers_mut()
                .append(IF_NONE_MATCH, value.parse().unwrap());
        }

        let (_, response) = tokio::join!(
            object(&storage, PATH, JPEG.len(), JPEG),
            server.handle(request, before_expiry())
        );
        assert_eq!(response.status(), expected);
        if expected == 200 {
            assert_eq!(bytes(response).await, JPEG);
        } else {
            assert!(bytes(response).await.is_empty());
        }
    }
}

#[tokio::test]
async fn if_range_requires_a_strong_tag_or_exact_date_and_pins_full_fallbacks() {
    let (server, storage) = origin().await;
    let data = file();
    let tag = validators(&server, &storage, &data).await;
    let weak = format!("W/{}", tag.to_str().unwrap());
    for (value, matches) in [
        (tag.to_str().unwrap(), true),
        (DATE, true),
        (&weak, false),
        ("\"stale\"", false),
        (EARLIER, false),
        (LATER, false),
        ("invalid", false),
    ] {
        let mut request = ranged("bytes=5000-5010");
        request
            .headers_mut()
            .insert(IF_RANGE, value.parse().unwrap());
        let send = async {
            prefix(&storage, &data).await;
            if matches {
                partial(&storage, PINNED, "bytes=5000-5010", &data, 5000..5011, 42).await;
            } else {
                object(&storage, PINNED, data.len(), &data).await;
            }
        };
        let (_, response) = tokio::join!(send, server.handle(request, before_expiry()));
        assert_eq!(response.headers()[ETAG], tag);
        if matches {
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(bytes(response).await, &data[5000..5011]);
        } else {
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key(CONTENT_RANGE));
            assert_eq!(bytes(response).await, data.as_slice());
        }
    }
}

#[tokio::test]
async fn h2c_unsatisfiable_ranges_only_need_object_bytes_for_explicit_inline() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let past_end = HeaderValue::from_static("bytes=10000-");

    for path in [
        "/photos/cGhvdG8uanBn/raw",
        "/photos/cGhvdG8uanBn/raw/disposition:attachment",
    ] {
        let mut request = signed(path);
        request.headers_mut().insert(RANGE, past_end.clone());
        let headers_only = async {
            let mut socket = accept_read(&storage, PATH, Some(PREFIX_RANGE)).await;
            let headers = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-4095/10000\r\nContent-Length: 4096\r\nx-goog-generation: 42\r\nLast-Modified: {DATE}\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();

            socket
        };
        let (_socket, response) = tokio::join!(
            headers_only,
            timeout(Duration::from_secs(3), get(&mut sender, request))
        );
        let response = response.expect("416 should not wait for the object body");
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(response.headers()[CONTENT_RANGE], "bytes */10000");
    }

    for (data, expected) in [
        (JPEG, StatusCode::RANGE_NOT_SATISFIABLE),
        (b"text".as_slice(), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut request = signed("/photos/cGhvdG8uanBn/raw/disposition:inline");
        request.headers_mut().insert(RANGE, past_end.clone());
        let (_, response) = tokio::join!(prefix(&storage, data), get(&mut sender, request));
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn unsatisfiable_ranges_report_total_size_unless_if_range_misses() {
    let (server, storage) = origin().await;
    let past_end = format!("bytes={}-", JPEG.len());
    for range in ["bytes=-0", &past_end, "bytes=9999-10000"] {
        let (_, response) = tokio::join!(
            prefix(&storage, JPEG),
            server.handle(ranged(range), before_expiry())
        );
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            response.headers()[CONTENT_RANGE],
            format!("bytes */{}", JPEG.len())
        );
        assert_eq!(
            bytes(response).await,
            r#"{"error":"range_not_satisfiable"}"#
        );
    }

    let mut request = ranged("bytes=9999-");
    request
        .headers_mut()
        .insert(IF_RANGE, HeaderValue::from_static("\"stale\""));
    let (_, response) = tokio::join!(
        prefix(&storage, JPEG),
        server.handle(request, before_expiry())
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bytes(response).await, JPEG);
}

#[tokio::test]
async fn empty_objects_have_validators_even_when_storage_rejects_the_prefix() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    for (expected, content_range) in [(416, ""), (416, "Content-Range: bytes */0\r\n"), (304, "")] {
        let mut request = ranged("bytes=1-");
        if expected == 304 {
            request
                .headers_mut()
                .insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
        }

        let send = async {
            let mut socket = accept_read(&storage, PATH, Some(PREFIX_RANGE)).await;
            let headers = format!(
                "HTTP/1.1 416 Invalid Range\r\n{content_range}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            object(&storage, PATH, 0, &[]).await;
        };
        let (_, response) = tokio::join!(send, get(&mut sender, request));
        assert_eq!(response.status(), expected);
        if expected == 416 {
            assert_eq!(response.headers()[CONTENT_RANGE], "bytes */0");
        } else {
            assert_eq!(response.headers()[LAST_MODIFIED], DATE);
        }

        let body = response.collect().await.unwrap().to_bytes();
        assert_eq!(body.is_empty(), expected == 304);
        let record = logs.take();
        assert_eq!(record["storage_reads"], 2);
        assert!(record.get("body_wait_ms").is_none());
        logs.assert_empty();
    }
}

#[tokio::test]
async fn conditional_headers_do_not_override_inline_eligibility_or_storage_encoding() {
    let (server, storage) = origin().await;
    for encoding in ["", "Content-Encoding: gzip\r\n"] {
        let mut request = signed(if encoding.is_empty() {
            "/photos/cGhvdG8uanBn/raw/disposition:inline"
        } else {
            "/photos/cGhvdG8uanBn/raw"
        });
        request
            .headers_mut()
            .insert(IF_NONE_MATCH, HeaderValue::from_static("*"));
        request
            .headers_mut()
            .insert(RANGE, HeaderValue::from_static("bytes=10-"));

        let send = async {
            let mut socket = accept_read(&storage, PATH, Some(PREFIX_RANGE)).await;
            let reply = format!(
                "HTTP/1.1 206 Partial Content\r\n{encoding}Content-Range: bytes 0-3/4\r\nContent-Length: 4\r\nx-goog-generation: 42\r\nLast-Modified: {DATE}\r\nConnection: close\r\n\r\ntext"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        };
        let (_, response) = tokio::join!(send, server.handle(request, before_expiry()));
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn dropping_a_partial_response_releases_the_raw_slot() {
    let (server, storage) = origin().await;
    let data = file();
    for range in ["bytes=0-5", "bytes=7000-"] {
        let send = async {
            prefix(&storage, &data).await;
            if range == "bytes=7000-" {
                partial(&storage, PINNED, range, &data, 7000..10000, 42).await;
            }
        };
        let (_, response) = tokio::join!(send, server.handle(ranged(range), before_expiry()));
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        let busy = server.handle(ranged(range), before_expiry()).await;
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
        drop(response);
    }

    let result = server.handle(signed("/docs/Lg/raw"), before_expiry()).await;
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn never_mixes_versions_or_exposes_the_identification_prefix_on_failure() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let data = file();
    for (generation, size) in [(43, 10000), (42, 9999)] {
        let send = async {
            prefix(&storage, &data).await;
            partial(
                &storage,
                PINNED,
                "bytes=7000-7001",
                &data[..size],
                7000..7002,
                generation,
            )
            .await;
        };
        let (_, response) = tokio::join!(send, get(&mut sender, ranged("bytes=7000-7001")));
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            response.collect().await.unwrap().to_bytes(),
            r#"{"error":"storage_failure"}"#
        );

        let record = logs.take();
        assert_eq!(record["reason"], "storage_failure");
        assert_eq!(record["storage_reads"], 2);
        assert!(record.get("body_wait_ms").is_none());
    }
}
