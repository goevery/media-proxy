use super::*;
use serde_json::json;
use tokio::time::{advance, pause, resume};

const PATH: &str = "/private-media/photo.jpg";

#[tokio::test]
async fn logs_one_summary_only_after_the_last_raw_bytes() {
    let (server, storage, entries) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let mut request = raw();
    request.headers_mut().insert(
        "traceparent",
        HeaderValue::from_static("00-005445aa7843bc8bf206b12000100000-7a2190356c3fc94b-01"),
    );
    let (mut socket, response) = tokio::join!(
        object(&storage, PATH, 4100, &[1; 4096]),
        get(&mut sender, request)
    );
    assert_eq!(response.status(), StatusCode::OK);
    entries.assert_empty();

    // Waiting for the rest of the object is not HTTP/2 backpressure.
    pause();
    advance(Duration::from_secs(2)).await;
    resume();
    socket.write_all(b"tail").await.unwrap();
    assert_eq!(response.collect().await.unwrap().to_bytes().len(), 4100);

    let record = entries.take();
    entries.assert_empty();
    let http = &record["httpRequest"];
    let latency: f64 = http["latency"]
        .as_str()
        .unwrap()
        .strip_suffix('s')
        .unwrap()
        .parse()
        .unwrap();
    let body_wait = record["body_wait_ms"].as_f64().expect("Raw frame wait");
    assert!(body_wait >= 2000.0);
    assert!(latency * 1000.0 >= record["headers_ms"].as_f64().unwrap() + body_wait);
    assert_eq!(
        record,
        json!({
            "severity": "INFO",
            "message": "Origin request finished",
            "httpRequest": {
                "requestMethod": "GET",
                "protocol": "HTTP/2",
                "status": 200,
                "latency": http["latency"],
            },
            "logging.googleapis.com/trace": "005445aa7843bc8bf206b12000100000",
            "logging.googleapis.com/trace_sampled": true,
            "operation": "raw",
            "storage_reads": 1,
            "body_wait_ms": body_wait,
            "outcome": "completed",
            "response_bytes": 4100,
            "headers_ms": record["headers_ms"],
            "write_wait_ms": 0.0,
        })
    );
}

#[tokio::test]
async fn rejections_never_echo_methods_urls_headers_or_private_identifiers() {
    let (server, _storage, entries) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    for (method, status, reason) in [
        ("GET", 403, "forbidden"),
        ("private-token", 405, "method_not_allowed"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(format!("{RAW}?Signature=secret"))
            .header(
                "x-client-request-url",
                "https://media.example.com/private-name",
            )
            .header("authorization", "Bearer private-token")
            .header("traceparent", "private-token")
            .header("user-agent", "private-agent")
            .body(())
            .unwrap();
        let response = get(&mut sender, request).await;
        let body = response.collect().await.unwrap().to_bytes();

        let record = entries.take();
        let http = &record["httpRequest"];
        assert_eq!(record["severity"], "INFO");
        assert_eq!(record["outcome"], "rejected");
        assert_eq!(record["reason"], reason);
        assert_eq!(record["response_bytes"], body.len());
        assert_eq!(http["status"], status);
        assert_eq!(
            http["requestMethod"].as_str(),
            (method == "GET").then_some("GET")
        );
        assert!(record.get("operation").is_none());
        assert!(record.get("logging.googleapis.com/trace").is_none());
        assert!(http.get("requestUrl").is_none());
        let serialized = record.to_string();
        for value in ["private", "secret", "Signature", "photos", "cGhvdG8uanBn"] {
            assert!(!serialized.contains(value));
        }
    }

    entries.assert_empty();
}

#[tokio::test]
async fn missing_malformed_or_duplicate_trace_context_does_not_affect_delivery() {
    const VALID: &str = "00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-01";

    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    for values in [&[][..], &["malformed"], &[VALID, VALID]] {
        let mut request = raw();
        for value in values {
            request
                .headers_mut()
                .append("traceparent", HeaderValue::from_static(value));
        }

        let (_, response) = tokio::join!(object(&storage, PATH, 0, &[]), get(&mut sender, request));
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.collect().await.unwrap().to_bytes().is_empty());

        let record = logs.take();
        assert_eq!(record["outcome"], "completed");
        assert_eq!(record["response_bytes"], 0);
        assert!(record.get("logging.googleapis.com/trace").is_none());
        assert!(record.get("logging.googleapis.com/trace_sampled").is_none());
    }

    logs.assert_empty();
}

#[tokio::test]
async fn truncated_raw_transfer_keeps_the_status_and_only_counts_submitted_bytes() {
    let (server, storage, entries) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let (socket, response) = tokio::join!(
        object(&storage, PATH, 8192, &[1; 4096]),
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
    drop(socket);
    assert!(body.collect().await.is_err());

    let record = entries.take();
    assert_eq!(record["httpRequest"]["status"], 200);
    assert_eq!(record["severity"], "WARNING");
    assert_eq!(record["outcome"], "interrupted");
    assert_eq!(record["reason"], "storage_failure");
    assert_eq!(record["response_bytes"], 4096);
    entries.assert_empty();
}

#[tokio::test]
async fn raw_saturation_and_storage_timeout_report_only_their_own_waits_and_reads() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    let (_socket, response) = tokio::join!(
        object(&storage, PATH, 8192, &[1; 4096]),
        get(&mut sender, raw())
    );
    assert_eq!(response.status(), StatusCode::OK);

    let excess = get(&mut sender, raw()).await;
    assert_eq!(excess.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        excess.collect().await.unwrap().to_bytes(),
        r#"{"error":"overloaded"}"#
    );
    let rejected = logs.take();
    assert_eq!(rejected["reason"], "raw_capacity_exhausted");
    assert_eq!(rejected["storage_reads"], 0);
    assert!(rejected.get("body_wait_ms").is_none());

    pause();
    assert!(response.collect().await.is_err());
    let interrupted = logs.take();
    assert_eq!(interrupted["outcome"], "interrupted");
    assert_eq!(interrupted["reason"], "storage_timeout");
    assert_eq!(interrupted["storage_reads"], 1);
    assert_eq!(interrupted["response_bytes"], 4096);
    assert!(interrupted["body_wait_ms"].as_f64().unwrap() >= 29_999.0);
    assert_eq!(interrupted["write_wait_ms"], 0.0);
    logs.assert_empty();
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_queued_image_records_only_the_elapsed_queue_wait() {
    let (server, _storage, logs) = logged_origin().await;
    let _active = server.image.hold_slot_for_test().await;
    let mut sender = h2c(server, 65535).await;
    assert!(
        timeout(Duration::from_secs(3), get(&mut sender, signed(IMAGE)))
            .await
            .is_err()
    );

    // Let h2 process the peer reset before the paused clock advances again.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let record = logs.take();
    assert_eq!(record["outcome"], "cancelled");
    assert_eq!(record["queue_ms"], 3000.0);
    assert_eq!(record["output_format"], "webp");
    assert!(record.get("download_ms").is_none());
    assert!(record.get("processing_ms").is_none());
    logs.assert_empty();
}

#[tokio::test(start_paused = true)]
async fn image_queue_expiration_is_a_rejection_and_counts_toward_latency() {
    let (server, _storage, entries) = logged_origin().await;
    let _active = server.image.hold_slot_for_test().await;
    let mut sender = h2c(server, 65535).await;
    let response = get(&mut sender, signed(IMAGE)).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    response.collect().await.unwrap();

    let record = entries.take();
    assert_eq!(record["httpRequest"]["status"], 503);
    assert_eq!(record["operation"], "image");
    assert_eq!(record["outcome"], "rejected");
    assert_eq!(record["reason"], "queue_timeout");
    assert_eq!(record["severity"], "WARNING");
    assert_eq!(record["queue_ms"], 10_000.0);
    assert_eq!(record["output_format"], "webp");
    for field in [
        "download_ms",
        "processing_ms",
        "input_bytes",
        "input_format",
        "result_width",
        "result_height",
        "storage_reads",
        "body_wait_ms",
    ] {
        assert!(record.get(field).is_none(), "{field}");
    }

    assert!(record["headers_ms"].as_f64().unwrap() >= 10_000.0);
    entries.assert_empty();
}
