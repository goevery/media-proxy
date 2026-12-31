use super::*;
use crate::logging::CapturedLogs;
use hyper::body::Incoming;
use hyper::client::conn::http2 as client;
use hyper::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, ETAG, LAST_MODIFIED};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

mod auth;
mod conversions;
mod image;
mod logging;
mod ranges;
mod raw;
mod shutdown;

const EXPIRES: u64 = 4_102_444_800;
const RAW: &str = "http://media.example.com/photos/cGhvdG8uanBn/raw";
const IMAGE: &str = "/photos/cGhvdG8uanBn/image/format:webp";
// Independent full-URL signature for the HTTPS equivalent of RAW, until 2100.
const QUERY: &str = "Expires=4102444800&KeyName=test&Signature=0jUVQcKp5Rk83yjexsB3xZaaubM=";
// A prefix grant for https://media.example.com/ lets us test paths independently.
const PREFIX: &str = "URLPrefix=aHR0cHM6Ly9tZWRpYS5leGFtcGxlLmNvbS8=&Expires=4102444800&KeyName=test&Signature=0qrM3WEut8FA0DuXHQXrJULxTvs=";
const JPEG: &[u8] = include_bytes!("../../../test/fixtures/oriented.jpg");
const DATE: &str = "Wed, 01 Jan 2025 00:00:00 GMT";

impl Server {
    async fn handle<B>(&self, request: Request<B>, now: SystemTime) -> Response<Body> {
        let mut log = RequestLog::start(request.method(), request.headers());

        self.respond(request, now, &mut log).await
    }
}

impl<'a> AuthorizedDelivery<'a> {
    pub(crate) fn for_test(bucket: &'a str, path: &'a str) -> Self {
        Self {
            request: DeliveryRequest::parse(path).unwrap(),
            bucket,
        }
    }
}

fn server(endpoint: &str) -> (Arc<Server>, CapturedLogs) {
    let verifier = Verifier::new(
        "media.example.com",
        [("test".into(), std::array::from_fn(|i| i as u8))].into(),
    );
    let buckets = [
        ("photos".into(), "private-media".into()),
        ("docs".into(), "private-docs".into()),
    ]
    .into();

    let (log, entries) = CapturedLogs::channel();
    let server = Arc::new(Server::new(
        verifier,
        buckets,
        gcs::Client::for_test(endpoint),
        crate::raw::Handler::new(1),
        crate::image::Handler::new(1, 1, crate::MAX_TRANSFORMATION_QUEUE_WAIT),
        log,
    ));

    (server, entries)
}

async fn origin() -> (Arc<Server>, TcpListener) {
    let (server, storage, _) = logged_origin().await;

    (server, storage)
}

async fn logged_origin() -> (Arc<Server>, TcpListener, CapturedLogs) {
    let storage = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", storage.local_addr().unwrap());
    let (server, entries) = server(&endpoint);

    (server, storage, entries)
}

fn before_expiry() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(EXPIRES - 1)
}

fn signed(path: &str) -> Request<()> {
    Request::get(format!("http://media.example.com{path}?{PREFIX}"))
        .version(hyper::Version::HTTP_2)
        .body(())
        .unwrap()
}

fn raw() -> Request<()> {
    Request::get(format!("{RAW}?{QUERY}")).body(()).unwrap()
}

async fn h2c(server: Arc<Server>, window: u32) -> client::SendRequest<String> {
    let (client, stream) = tokio::io::duplex(65536);
    tokio::spawn(server.serve_connection(stream, before_expiry, std::future::pending::<()>()));
    let (sender, connection) = client::Builder::new(TokioExecutor::new())
        .initial_stream_window_size(window)
        .handshake(TokioIo::new(client))
        .await
        .unwrap();
    tokio::spawn(connection);

    sender
}

async fn accept(storage: &TcpListener, path: &str) -> TcpStream {
    accept_read(storage, path, None).await
}

async fn accept_read(storage: &TcpListener, path: &str, range: Option<&str>) -> TcpStream {
    let (socket, _) = timeout(Duration::from_secs(3), storage.accept())
        .await
        .expect("expected an object read")
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
    }
    assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
    assert!(request.contains("\r\nauthorization: Bearer fixture\r\n"));
    assert!(!request.contains("Signature="));
    assert!(!request.contains("\r\nif-"));
    let ranges: Vec<_> = request
        .lines()
        .filter_map(|line| line.strip_prefix("range: "))
        .collect();
    assert_eq!(ranges, range.as_slice());

    reader.into_inner()
}

async fn object(storage: &TcpListener, path: &str, size: usize, initial: &[u8]) -> TcpStream {
    let mut socket = accept(storage, path).await;
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nx-goog-generation: 42\r\nLast-Modified: {DATE}\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=untrusted\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(initial).await.unwrap();

    socket
}

async fn get(sender: &mut client::SendRequest<String>, request: Request<()>) -> Response<Incoming> {
    sender
        .send_request(request.map(|_| String::new()))
        .await
        .unwrap()
}

async fn bytes(response: Response<Body>) -> Bytes {
    response.into_body().collect().await.unwrap().to_bytes()
}

#[tokio::test]
async fn maps_pre_header_failures_without_exposing_storage_details() {
    let (server, storage, logs) = logged_origin().await;
    let mut sender = h2c(server, 65535).await;
    for (status, headers, expected, code, outcome, severity) in [
        (404, "", 404, "not_found", "rejected", "INFO"),
        (403, "", 502, "storage_failure", "failed", "ERROR"),
        (504, "", 504, "timeout", "failed", "WARNING"),
        (
            200,
            "Content-Encoding: gzip\r\n",
            422,
            "unacceptable_delivery",
            "rejected",
            "INFO",
        ),
    ] {
        for (request, operation) in [(raw(), "raw"), (signed(IMAGE), "image")] {
            let reply = async {
                let mut socket = accept(&storage, "/private-media/photo.jpg").await;
                let response = format!(
                    "HTTP/1.1 {status} Private\r\n{headers}Content-Length: 6\r\n\r\nsecret"
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            };
            let (_, response) = tokio::join!(reply, get(&mut sender, request));
            assert_eq!(response.status(), expected);
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            let body = response.collect().await.unwrap().to_bytes();
            assert_eq!(body, format!(r#"{{"error":"{code}"}}"#));

            let record = logs.take();
            assert_eq!(record["severity"], severity);
            assert_eq!(record["operation"], operation);
            assert_eq!(record["outcome"], outcome);
            let reason = match expected {
                504 => "storage_timeout",
                422 => "unsupported_encoding",
                _ => code,
            };
            assert_eq!(record["reason"], reason);
            if operation == "raw" {
                assert_eq!(record["storage_reads"], 1);
                assert!(record.get("body_wait_ms").is_none());
            } else {
                assert!(record["download_ms"].is_number());
                assert!(record.get("input_bytes").is_none());
                assert!(record.get("processing_ms").is_none());
            }

            assert_eq!(record["httpRequest"]["status"], expected);
            assert_eq!(record["response_bytes"], body.len());
            let serialized = record.to_string();
            for value in [
                "Private",
                "private-media",
                "secret",
                "photo.jpg",
                "Signature",
                "cGhvdG8uanBn",
            ] {
                assert!(!serialized.contains(value));
            }
        }
    }

    logs.assert_empty();
}
