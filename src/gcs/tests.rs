use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use google_cloud_auth::credentials::{CredentialsProvider, EntityTag};
use google_cloud_auth::errors::CredentialsError;
use hyper::http::Extensions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{advance, pause};

const VALIDATORS: &str =
    "x-goog-generation: 42\r\nLast-Modified: Wed, 01 Jan 2025 00:00:00 GMT\r\n";
const PATH: &str = "/photos/cGhvdG8uanBn/raw";

#[derive(Debug)]
enum TestCredentials {
    Valid,
    Unavailable,
    Stalled,
}

impl CredentialsProvider for TestCredentials {
    async fn headers(
        &self,
        _: Extensions,
    ) -> Result<CacheableResource<HeaderMap>, CredentialsError> {
        match self {
            Self::Valid => {}
            Self::Unavailable => return Err(CredentialsError::from_msg(false, "private details")),
            Self::Stalled => return std::future::pending().await,
        }

        let mut data = HeaderMap::new();
        data.insert(AUTHORIZATION, "Bearer fixture".parse().unwrap());

        Ok(CacheableResource::New {
            entity_tag: EntityTag::new(),
            data,
        })
    }
}

impl Client {
    pub(crate) fn for_test(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            ..Self::new(TestCredentials::Valid.into()).unwrap()
        }
    }
}

async fn mock() -> (Client, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());

    (Client::for_test(&endpoint), listener)
}

async fn accept(listener: TcpListener) -> (String, TcpStream) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
    }

    (request, reader.into_inner())
}

async fn exchange(
    response: String,
    range: Option<ByteRange>,
    generation: Option<NonZeroU64>,
) -> (String, Result<ObjectRead, Error>) {
    let (client, listener) = mock().await;
    let delivery = AuthorizedDelivery::for_test("private-media", PATH);
    let reply = async {
        let (request, mut socket) = accept(listener).await;
        socket.write_all(response.as_bytes()).await.unwrap();

        request
    };

    tokio::join!(reply, client.read(&delivery, range, generation))
}

#[tokio::test(start_paused = true)]
async fn requires_authentication_within_the_header_deadline_before_sending() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let delivery = AuthorizedDelivery::for_test("private-media", PATH);
    let anonymous = google_cloud_auth::credentials::anonymous::Builder::new().build();

    for (credentials, expected) in [
        (anonymous, Error::Upstream),
        (TestCredentials::Unavailable.into(), Error::Upstream),
        (TestCredentials::Stalled.into(), Error::Timeout),
    ] {
        let client = Client {
            endpoint: endpoint.clone(),
            ..Client::new(credentials).unwrap()
        };
        let result = tokio::select! {
            _ = listener.accept() => panic!("unexpected storage connection"),
            result = client.read(&delivery, None, None) => result,
        };
        assert_eq!(result.err(), Some(expected));
    }
}

#[tokio::test]
async fn sends_an_authenticated_get_and_streams_before_the_object_finishes() {
    let (client, listener) = mock().await;
    let object = URL_SAFE_NO_PAD.encode("/a//.././%2F\\ ?#é.jpg");
    let path = format!("/photos/{object}/raw");
    let delivery = AuthorizedDelivery::for_test("private.media", &path);
    let reply = async {
        let (request, mut socket) = accept(listener).await;
        assert!(request.starts_with(
            "GET /private.media/%2Fa%2F%2F..%2F.%2F%252F%5C%20%3F%23%C3%A9.jpg HTTP/1.1\r\n"
        ));
        assert!(request.contains("\r\nauthorization: Bearer fixture\r\n"));
        assert!(request.contains("\r\naccept-encoding: gzip\r\n"));
        assert!(!request.contains("\r\nrange:"));

        let headers = format!(
            "HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: 6\r\nx-goog-stored-content-encoding: identity\r\n\r\nabc"
        );
        socket.write_all(headers.as_bytes()).await.unwrap();

        socket
    };

    let (mut socket, result) = tokio::join!(reply, client.read(&delivery, None, None));
    let mut read = result.unwrap();
    assert_eq!(read.generation.get(), 42);
    assert_eq!(
        read.last_modified,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_735_689_600)
    );
    assert_eq!(read.size, 6);
    assert_eq!(read.range, 0..6);
    assert_eq!(read.chunk().await.unwrap().unwrap(), "abc");

    pause();
    advance(READ_TIMEOUT * 2).await;
    tokio::time::resume();
    socket.write_all(b"def").await.unwrap();
    assert_eq!(read.chunk().await.unwrap().unwrap(), "def");
    assert_eq!(read.chunk().await.unwrap(), None);
}

#[tokio::test]
async fn bounded_downloads_return_exact_bytes_for_small_and_fragmented_objects() {
    let delivery = AuthorizedDelivery::for_test("private-media", PATH);
    let data: Vec<_> = (0..200_000).map(|i| (i % 251) as u8).collect();
    for size in [0, 42, data.len()] {
        let (client, listener) = mock().await;
        let send = async {
            let (request, mut socket) = accept(listener).await;
            assert!(!request.contains("\r\nrange:"));
            let headers = format!("HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: {size}\r\n\r\n");
            socket.write_all(headers.as_bytes()).await.unwrap();
            for chunk in data[..size].chunks(4096) {
                socket.write_all(chunk).await.unwrap();
            }
        };
        let (_, result) = tokio::join!(send, client.download(&delivery, size));
        assert_eq!(result.unwrap(), &data[..size]);
    }
}

#[tokio::test]
async fn bounded_downloads_check_the_stream_against_the_stored_size() {
    let delivery = AuthorizedDelivery::for_test("private-media", PATH);
    for (size, error) in [
        (2, Error::Upstream),
        (4, Error::Upstream),
        (5, Error::TooLarge),
    ] {
        let (client, listener) = mock().await;
        let send = async {
            let (_, mut socket) = accept(listener).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\n{VALIDATORS}x-goog-stored-content-length: {size}\r\nConnection: close\r\n\r\nabc"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        };
        let (_, result) = tokio::join!(send, client.download(&delivery, 4));
        assert_eq!(result.unwrap_err(), error);
    }
}

#[tokio::test]
async fn selects_the_same_generation_for_closed_open_and_suffix_reads() {
    for (range, wire, span, expected_range) in [
        (ByteRange::Closed { first: 1, last: 3 }, "1-3", "1-3", 1..4),
        (
            ByteRange::Closed {
                first: 2,
                last: u64::MAX,
            },
            "2-18446744073709551615",
            "2-4",
            2..5,
        ),
        (ByteRange::From(2), "2-", "2-4", 2..5),
        (ByteRange::Suffix(3), "-3", "2-4", 2..5),
    ] {
        let response = format!(
            "HTTP/1.1 206 Partial Content\r\n{VALIDATORS}Content-Range: bytes {span}/5\r\nContent-Length: 3\r\nx-goog-stored-content-length: 5\r\n\r\nxyz"
        );
        let (request, result) = exchange(response, Some(range), NonZeroU64::new(42)).await;
        assert!(request.starts_with("GET /private-media/photo.jpg?generation=42 HTTP/1.1\r\n"));
        assert!(request.contains(&format!("\r\nrange: bytes={wire}\r\n")));

        let mut read = result.unwrap();
        assert_eq!(read.range, expected_range);
        assert_eq!(read.size, 5);
        assert_eq!(read.chunk().await.unwrap().unwrap(), "xyz");
        assert_eq!(read.chunk().await.unwrap(), None);
    }
}

#[tokio::test]
async fn treats_empty_objects_as_success() {
    let response = format!("HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: 0\r\n\r\n");
    let mut read = exchange(response, None, None).await.1.unwrap();
    assert_eq!(read.range, 0..0);
    assert_eq!(read.chunk().await.unwrap(), None);
}

#[tokio::test]
async fn never_normalizes_standalone_dot_names() {
    let client = Client::for_test("http://127.0.0.1:0");
    for path in ["/photos/Lg/raw", "/photos/Li4/raw"] {
        let delivery = AuthorizedDelivery::for_test("private-media", path);
        assert_eq!(
            client.read(&delivery, None, None).await.err(),
            Some(Error::NotFound)
        );
    }
}

#[tokio::test]
async fn rejects_encoded_objects_bad_metadata_and_conflicting_lengths() {
    for (headers, error) in [
        ("Content-Encoding: gzip\r\n", Error::UnsupportedEncoding),
        (
            "X-Goog-Stored-Content-Encoding: br\r\n",
            Error::UnsupportedEncoding,
        ),
        ("x-goog-generation: 43\r\n", Error::Upstream),
        ("x-goog-stored-content-length: 9\r\n", Error::Upstream),
        ("Content-Range: bytes 0-2/3\r\n", Error::Upstream),
    ] {
        let response =
            format!("HTTP/1.1 200 OK\r\n{VALIDATORS}{headers}Content-Length: 3\r\n\r\nxyz");
        assert_eq!(exchange(response, None, None).await.1.err(), Some(error));
    }

    for headers in [
        "Last-Modified: Wed, 01 Jan 2025 00:00:00 GMT\r\n",
        "x-goog-generation: 42\r\n",
        "x-goog-generation: 42\r\nLast-Modified: garbage\r\n",
        "x-goog-generation: 0\r\nLast-Modified: Wed, 01 Jan 2025 00:00:00 GMT\r\n",
    ] {
        let response = format!("HTTP/1.1 200 OK\r\n{headers}Content-Length: 0\r\n\r\n");
        assert_eq!(
            exchange(response, None, None).await.1.err(),
            Some(Error::Upstream)
        );
    }
}

#[tokio::test]
async fn rejects_ignored_misaligned_or_inconsistent_ranges() {
    for (status, headers) in [
        (200, ""),
        (206, ""),
        (206, "Content-Range: bytes 0-2/5\r\n"),
        (206, "Content-Range: bytes 2-4/*\r\n"),
        (206, "Content-Range: bytes 2-4/6\r\n"),
        (
            206,
            "Content-Range: bytes 2-4/5\r\nx-goog-stored-content-length: 6\r\n",
        ),
        (206, "Content-Range: bytes 2-3/4\r\n"),
    ] {
        let response =
            format!("HTTP/1.1 {status} OK\r\n{VALIDATORS}{headers}Content-Length: 3\r\n\r\nxyz");
        let result = exchange(response, Some(ByteRange::From(2)), None).await.1;
        assert_eq!(result.err(), Some(Error::Upstream));
    }
}

#[tokio::test]
async fn classifies_failures_without_following_redirects_or_exposing_details() {
    for (status, extra, expected) in [
        (404, "", Error::NotFound),
        (403, "", Error::Upstream),
        (412, "", Error::Upstream),
        (
            416,
            "Content-Range: bytes */5\r\n",
            Error::Unsatisfiable { size: Some(5) },
        ),
        (416, "", Error::Unsatisfiable { size: None }),
        (416, "Content-Range: bytes */11\r\n", Error::Upstream),
        (504, "", Error::Timeout),
        (302, "Location: /redirect\r\n", Error::Upstream),
    ] {
        let response =
            format!("HTTP/1.1 {status} Private\r\n{extra}Content-Length: 6\r\n\r\nsecret");
        let (_, result) = exchange(response, Some(ByteRange::From(10)), None).await;
        assert_eq!(result.err(), Some(expected));
    }
}

#[tokio::test]
async fn fails_when_a_pinned_generation_disappears_or_changes() {
    for response in [
        "HTTP/1.1 404 Missing\r\nContent-Length: 0\r\n\r\n".to_owned(),
        format!("HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: 0\r\n\r\n"),
    ] {
        let (_, result) = exchange(response, None, NonZeroU64::new(43)).await;
        assert_eq!(result.err(), Some(Error::Upstream));
    }
}

#[tokio::test]
async fn detects_an_interrupted_download_without_retrying() {
    let response = format!("HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: 6\r\n\r\nabc");
    let mut read = exchange(response, None, None).await.1.unwrap();
    assert_eq!(read.chunk().await.unwrap().unwrap(), "abc");
    assert_eq!(read.chunk().await, Err(Error::Upstream));
}

#[tokio::test]
async fn times_out_stalled_headers_and_stalled_body_reads() {
    let (client, listener) = mock().await;
    let delivery = AuthorizedDelivery::for_test("private-media", PATH);
    let stall = async {
        let (_, socket) = accept(listener).await;
        pause();
        advance(HEADER_TIMEOUT + Duration::from_secs(1)).await;

        socket
    };
    let (_socket, result) = tokio::join!(stall, client.read(&delivery, None, None));
    assert_eq!(result.err(), Some(Error::Timeout));
    tokio::time::resume();

    let (client, listener) = mock().await;
    let reply = async {
        let (_, mut socket) = accept(listener).await;
        let response = format!("HTTP/1.1 200 OK\r\n{VALIDATORS}Content-Length: 6\r\n\r\n");
        socket.write_all(response.as_bytes()).await.unwrap();

        socket
    };
    let (_socket, result) = tokio::join!(reply, client.read(&delivery, None, None));
    let mut read = result.unwrap();
    pause();
    assert_eq!(read.chunk().await, Err(Error::Timeout));
}
