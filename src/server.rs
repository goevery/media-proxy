use crate::delivery::{DeliveryRequest, ParseError};
use crate::signed_url::Verifier;
use crate::{gcs, image, raw};
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER, VARY, X_CONTENT_TYPE_OPTIONS,
};
use hyper::{Method, Request, Response, StatusCode, server::conn::http2, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::{collections::HashMap, convert::Infallible, time::SystemTime};
use tokio::io::{AsyncRead, AsyncWrite};

const FORBIDDEN: (StatusCode, &str) = (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#);
const NOT_FOUND: (StatusCode, &str) = (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#);
pub(crate) const NOT_IMPLEMENTED: (StatusCode, &str) = (
    StatusCode::NOT_IMPLEMENTED,
    r#"{"error":"not_implemented"}"#,
);

pub(crate) struct Server {
    verifier: Verifier,
    buckets: HashMap<String, String>,
    storage: gcs::Client,
    raw: raw::Handler,
}

/// Only the HTTP layer can construct this after verifying and parsing the same request.
pub(crate) struct AuthorizedDelivery<'a> {
    request: DeliveryRequest<'a>,
    bucket: &'a str,
}

impl AuthorizedDelivery<'_> {
    pub(crate) fn is_raw(&self) -> bool {
        self.request.is_raw()
    }

    pub(crate) fn object(&self) -> (&str, &str) {
        (self.bucket, &self.request.object)
    }
}

impl Server {
    pub(crate) fn new(
        verifier: Verifier,
        buckets: HashMap<String, String>,
        storage: gcs::Client,
        raw: raw::Handler,
    ) -> Self {
        Self {
            verifier,
            buckets,
            storage,
            raw,
        }
    }

    pub(crate) async fn serve_connection(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        now: impl Fn() -> SystemTime,
    ) -> hyper::Result<()> {
        let handler = service_fn(|request| {
            std::future::ready(Ok::<_, Infallible>(self.handle(request, now())))
        });

        http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(stream), handler)
            .await
    }

    fn handle<B>(&self, request: Request<B>, now: SystemTime) -> Response<String> {
        let mut response = Response::builder()
            .header(CACHE_CONTROL, "private, no-store")
            .header(VARY, "Origin")
            .header(X_CONTENT_TYPE_OPTIONS, "nosniff");

        let (status, body) = if request.method() == Method::GET {
            self.get(&request, now)
        } else {
            response = response.header(ALLOW, "GET");

            (
                StatusCode::METHOD_NOT_ALLOWED,
                r#"{"error":"method_not_allowed"}"#,
            )
        };

        if status == StatusCode::SERVICE_UNAVAILABLE {
            response = response.header(RETRY_AFTER, "2");
        }

        let body = if request.method() == Method::HEAD {
            String::new()
        } else {
            body.to_owned()
        };

        response
            .status(status)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .expect("response headers are static and valid")
    }

    fn get<B>(&self, request: &Request<B>, now: SystemTime) -> (StatusCode, &'static str) {
        let Ok(elapsed) = now.duration_since(SystemTime::UNIX_EPOCH) else {
            return FORBIDDEN;
        };

        if self.verifier.verify_at(request, elapsed.as_secs()).is_err() {
            return FORBIDDEN;
        }

        let parsed = match DeliveryRequest::parse(request.uri().path()) {
            Ok(parsed) => parsed,
            Err(ParseError::NotDelivery) => return NOT_FOUND,
            Err(ParseError::InvalidPath) => {
                return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_path"}"#);
            }
            Err(ParseError::Unacceptable) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    r#"{"error":"unacceptable_delivery"}"#,
                );
            }
        };

        let Some(bucket) = self.buckets.get(parsed.alias) else {
            return NOT_FOUND;
        };

        let delivery = AuthorizedDelivery {
            request: parsed,
            bucket,
        };

        if delivery.is_raw() {
            self.raw.serve(delivery, &self.storage)
        } else {
            image::serve(delivery, &self.storage)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const EXPIRES: u64 = 4_102_444_800;
    const RAW: &str = "http://media.example.com/photos/cGhvdG8uanBn/raw";
    // Independent full-URL signature for the HTTPS equivalent of RAW, until 2100.
    const QUERY: &str = "Expires=4102444800&KeyName=test&Signature=0jUVQcKp5Rk83yjexsB3xZaaubM=";

    // A prefix grant for https://media.example.com/ lets us test path errors independently.
    const PREFIX: &str = "URLPrefix=aHR0cHM6Ly9tZWRpYS5leGFtcGxlLmNvbS8=&Expires=4102444800&KeyName=test&Signature=0qrM3WEut8FA0DuXHQXrJULxTvs=";

    fn server() -> Server {
        let verifier = Verifier::new(
            "media.example.com",
            [("test".into(), std::array::from_fn(|i| i as u8))].into(),
        );
        let buckets = [
            ("photos".into(), "private-media".into()),
            ("docs".into(), "private-docs".into()),
        ]
        .into();

        Server::new(
            verifier,
            buckets,
            gcs::Client::for_test("http://127.0.0.1:0"),
            raw::Handler::new(1),
        )
    }

    impl<'a> AuthorizedDelivery<'a> {
        pub(crate) fn for_test(bucket: &'a str, path: &'a str) -> Self {
            Self {
                request: DeliveryRequest::parse(path).unwrap(),
                bucket,
            }
        }
    }

    fn before_expiry() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(EXPIRES - 1)
    }

    fn signed_get(path: &str) -> Response<String> {
        let request = Request::get(format!("http://media.example.com{path}?{PREFIX}"))
            .version(hyper::Version::HTTP_2)
            .body(())
            .unwrap();

        server().handle(request, before_expiry())
    }

    #[test]
    fn dispatches_signed_requests_to_raw_and_image_handlers() {
        // Each handler checks its input kind before returning the shared stub response.
        for path in [
            "/photos/cGhvdG8uanBn/raw",
            "/docs/cGhvdG8uanBn/raw/disposition:attachment",
            "/photos/cGhvdG8uanBn/image/format:jpeg",
            "/photos/cGhvdG8uanBn/image/width:320,format:webp,disposition:attachment",
        ] {
            let response = signed_get(path);

            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
            assert_eq!(response.body(), r#"{"error":"not_implemented"}"#);
        }
    }

    #[test]
    fn raw_saturation_only_affects_authorized_raw_requests_to_configured_buckets() {
        let server = server();
        let get = |url: &str| {
            let request = Request::get(url).body(()).unwrap();
            server.handle(request, before_expiry())
        };
        let signed = format!("{RAW}?{QUERY}");
        let occupied = server.raw.occupy_slot();

        let response = get(&signed);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "2");
        assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
        assert_eq!(response.body(), r#"{"error":"overloaded"}"#);

        for (path, expected) in [
            ("/docs/YQ/raw", StatusCode::SERVICE_UNAVAILABLE),
            ("/photos/YQ/image/format:webp", StatusCode::NOT_IMPLEMENTED),
            ("/unknown/YQ/raw", StatusCode::NOT_FOUND),
            ("/photos//raw", StatusCode::BAD_REQUEST),
        ] {
            let response = get(&format!("http://media.example.com{path}?{PREFIX}"));
            assert_eq!(response.status(), expected);
        }

        assert_eq!(get(RAW).status(), StatusCode::FORBIDDEN);
        drop(occupied);

        let response = get(&signed);
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert!(!response.headers().contains_key(RETRY_AFTER));
    }

    #[test]
    fn resolves_only_configured_aliases_after_authorization_and_parsing() {
        for path in [
            "/unknown/YQ/raw",
            "/unknown/YQ/image/format:webp",
            "/private-media/YQ/raw",
        ] {
            let response = signed_get(path);

            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.body(), r#"{"error":"not_found"}"#);

            let unsigned = Request::get(path)
                .header("host", "media.example.com")
                .body(())
                .unwrap();

            assert_eq!(
                server().handle(unsigned, before_expiry()).status(),
                StatusCode::FORBIDDEN
            );
        }

        assert_eq!(
            signed_get("/unknown//raw").status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            signed_get("/unknown/YQ/image/width:8193,format:jpeg").status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn missing_or_invalid_grants_are_denied_before_routing_or_parsing() {
        for path in [
            "/",
            "/unknown",
            "/photos//raw",
            "/photos/cGhvdG8uanBn/image/width:8193,format:jpeg",
            "/photos/cGhvdG8uanBn/image/format:jpg?Signature=secret",
            "/photos/cGhvdG8uanBn/image/width:320?format=webp",
            "/photos/cGhvdG8uanBn/raw",
            "/photos/cGhvdG8uanBn/raw/disposition:attachment",
            "/photos/cGhvdG8uanBn/image/width:320,format:webp?Expires=123&KeyName=test&Signature=secret",
        ] {
            let request = Request::get(path)
                .header("host", "media.example.com")
                .header("range", "bytes=0-1")
                .header("if-none-match", "*")
                .body(())
                .unwrap();

            let response = server().handle(request, before_expiry());

            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.body(), r#"{"error":"forbidden"}"#);
            assert_eq!(response.headers()[VARY], "Origin");
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
            assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
    }

    #[test]
    fn checks_expiry_at_the_start_of_each_request() {
        let server = server();
        let signed = format!("{RAW}?{QUERY}");
        let expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(EXPIRES);

        for (now, expected) in [
            (
                expiry - Duration::from_nanos(1),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (expiry, StatusCode::FORBIDDEN),
            (
                SystemTime::UNIX_EPOCH - Duration::from_secs(1),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let request = Request::get(&signed)
                .header("range", "bytes=0-1")
                .body(())
                .unwrap();

            assert_eq!(server.handle(request, now).status(), expected);
        }
    }

    #[test]
    fn unknown_paths_are_not_delivery_routes() {
        for path in [
            "/",
            "/info",
            "/livez",
            "/readyz",
            "/photos/cGhvdG8uanBn/other",
            "/photos/cGhvdG8uanBn/original",
        ] {
            let response = signed_get(path);

            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(response.body(), r#"{"error":"not_found"}"#);
        }
    }

    #[test]
    fn malformed_delivery_paths_are_bad_requests() {
        for path in [
            "//cGhvdG8uanBn/raw",
            "/photos//raw",
            "/photos/cGhvdG8uanBn/raw/",
            "/photos/cGhvdG8uanBn/image",
            "/photos/cGhvdG8uanBn/image/",
            "/photos/cGhvdG8uanBn/image/format:jpeg/extra",
            "/photos/cGhvdG8uanBn/image/format:jpg",
            "/photos/cGhvdG8uanBn/image/width:320",
            "/photos/cGhvdG8uanBn/raw/filename:Li4",
            "/photos/cGhvdG8uanBn/image/width=320,format=webp",
            "/photos/cGhvdG8uanBn/raw/disposition=attachment",
        ] {
            let response = signed_get(path);

            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response.body(), r#"{"error":"invalid_path"}"#);
        }
    }

    #[test]
    fn unacceptable_deliveries_return_a_generic_error() {
        for path in [
            "/photos/cGhvdG8uanBn/image/width:8193,format:jpeg",
            "/photos/cGhvdG8uanBn/image/format:webp,filename:cGhvdG8uanBn",
        ] {
            let response = signed_get(path);

            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(response.body(), r#"{"error":"unacceptable_delivery"}"#);
        }
    }

    #[test]
    fn only_get_is_supported() {
        for method in [Method::HEAD, Method::POST, Method::OPTIONS] {
            let request = Request::builder()
                .method(&method)
                .uri("/photos/cGhvdG8uanBn/raw")
                .body(())
                .unwrap();

            let response = server().handle(request, before_expiry());

            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[ALLOW], "GET");
            assert_eq!(response.body().is_empty(), method == Method::HEAD);
        }
    }

    #[tokio::test]
    async fn authorizes_each_request_on_the_same_h2c_connection() {
        let (client, stream) = tokio::io::duplex(4096);
        tokio::spawn(async move { server().serve_connection(stream, before_expiry).await });

        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(client))
                .await
                .unwrap();
        tokio::spawn(connection);

        let signed = format!("{RAW}?{QUERY}");

        for (request, expected) in [
            (Request::get(&signed), StatusCode::NOT_IMPLEMENTED),
            (Request::get(RAW), StatusCode::FORBIDDEN),
            (
                Request::get(signed.replace("/raw", "/raw/disposition:attachment")),
                StatusCode::FORBIDDEN,
            ),
            (
                Request::get(RAW)
                    .header("x-client-request-url", signed.replace("http:", "https:"))
                    .header("range", "bytes=0-1")
                    .header("origin", "https://example.org"),
                StatusCode::NOT_IMPLEMENTED,
            ),
        ] {
            let response = sender
                .send_request(request.body(String::new()).unwrap())
                .await
                .unwrap();

            assert_eq!(response.version(), hyper::Version::HTTP_2);
            assert_eq!(response.status(), expected);
            assert_eq!(response.headers()[VARY], "Origin");
        }
    }

    #[tokio::test]
    async fn rejects_http1_instead_of_negotiating_a_fallback() {
        use tokio::io::AsyncWriteExt;

        let (mut client, stream) = tokio::io::duplex(4096);
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: media.example.com\r\n\r\n")
            .await
            .unwrap();
        client.shutdown().await.unwrap();

        assert!(
            server()
                .serve_connection(stream, before_expiry)
                .await
                .is_err()
        );
    }
}
