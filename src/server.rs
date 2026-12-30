use crate::delivery::{DeliveryRequest, ParseError};
use crate::signed_url::Verifier;
use hyper::header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, VARY, X_CONTENT_TYPE_OPTIONS};
use hyper::{Method, Request, Response, StatusCode, server::conn::http2, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::{convert::Infallible, sync::Arc};
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) async fn serve_connection(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    verifier: Arc<Verifier>,
) -> hyper::Result<()> {
    let handler = service_fn(move |request| {
        std::future::ready(Ok::<_, Infallible>(handle(request, &verifier)))
    });
    http2::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), handler)
        .await
}

/// Only the HTTP layer can construct this after verifying and parsing the same request.
#[expect(dead_code, reason = "the HTTP stub does not serve media yet")]
pub(crate) struct AuthorizedDelivery<'a>(DeliveryRequest<'a>);

fn serve(_delivery: AuthorizedDelivery<'_>) -> (StatusCode, &'static str) {
    (
        StatusCode::NOT_IMPLEMENTED,
        r#"{"error":"not_implemented"}"#,
    )
}

fn handle<B>(request: Request<B>, verifier: &Verifier) -> Response<String> {
    let mut response = Response::builder()
        .header(CACHE_CONTROL, "private, no-store")
        .header(VARY, "Origin")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff");

    let (status, body) = if request.method() != Method::GET {
        response = response.header(ALLOW, "GET");
        (
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"error":"method_not_allowed"}"#,
        )
    } else if verifier.verify(&request).is_err() {
        (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#)
    } else {
        match DeliveryRequest::parse(request.uri().path()) {
            Ok(delivery) => serve(AuthorizedDelivery(delivery)),
            Err(ParseError::NotDelivery) => (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
            Err(ParseError::InvalidPath) => {
                (StatusCode::BAD_REQUEST, r#"{"error":"invalid_path"}"#)
            }
            Err(ParseError::Unacceptable) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                r#"{"error":"unacceptable_delivery"}"#,
            ),
        }
    };

    response
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(if request.method() == Method::HEAD {
            String::new()
        } else {
            body.to_owned()
        })
        .expect("response headers are static and valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &str = "http://media.example.com/photos/cGhvdG8uanBn/raw";
    // Independent full-URL signature for the HTTPS equivalent of RAW, until 2100.
    const QUERY: &str = "Expires=4102444800&KeyName=test&Signature=0jUVQcKp5Rk83yjexsB3xZaaubM=";

    // A prefix grant for https://media.example.com/ lets us test path errors independently.
    const PREFIX: &str = "URLPrefix=aHR0cHM6Ly9tZWRpYS5leGFtcGxlLmNvbS8=&Expires=4102444800&KeyName=test&Signature=0qrM3WEut8FA0DuXHQXrJULxTvs=";

    fn signed_get(path: &str) -> Response<String> {
        let request = Request::get(format!("http://media.example.com{path}?{PREFIX}"))
            .version(hyper::Version::HTTP_2)
            .body(())
            .unwrap();
        handle(request, &verifier())
    }

    fn verifier() -> Verifier {
        Verifier::new(
            "media.example.com",
            [("test".into(), std::array::from_fn(|i| i as u8))].into(),
        )
    }

    #[test]
    fn missing_or_invalid_grants_are_denied_before_routing_or_parsing() {
        for path in [
            "/",
            "/unknown",
            "/photos//raw",
            "/photos/cGhvdG8uanBn/image/width=8193,format=jpeg",
            "/photos/cGhvdG8uanBn/image/format=jpg?Signature=secret",
            "/photos/cGhvdG8uanBn/image/width=320?format=webp",
            "/photos/cGhvdG8uanBn/raw",
            "/photos/cGhvdG8uanBn/raw/disposition=attachment",
            "/photos/cGhvdG8uanBn/image/width=320,format=webp?Expires=123&KeyName=test&Signature=secret",
        ] {
            let request = Request::get(path)
                .header("host", "media.example.com")
                .header("range", "bytes=0-1")
                .header("if-none-match", "*")
                .body(())
                .unwrap();
            let response = handle(request, &verifier());
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.body(), r#"{"error":"forbidden"}"#);
            assert_eq!(response.headers()[VARY], "Origin");
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
            assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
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
            "/photos/cGhvdG8uanBn/image/format=jpeg/extra",
            "/photos/cGhvdG8uanBn/image/format=jpg",
            "/photos/cGhvdG8uanBn/image/width=320",
            "/photos/cGhvdG8uanBn/raw/filename=Li4",
        ] {
            let response = signed_get(path);
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response.body(), r#"{"error":"invalid_path"}"#);
        }
    }

    #[test]
    fn unacceptable_deliveries_return_a_generic_error() {
        for path in [
            "/photos/cGhvdG8uanBn/image/width=8193,format=jpeg",
            "/photos/cGhvdG8uanBn/image/format=webp,filename=cGhvdG8uanBn",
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
            let response = handle(request, &verifier());
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[ALLOW], "GET");
            assert_eq!(response.body().is_empty(), method == Method::HEAD);
        }
    }

    #[tokio::test]
    async fn authorizes_each_request_on_the_same_h2c_connection() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(serve_connection(server, Arc::new(verifier())));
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
                Request::get(signed.replace("/raw", "/raw/disposition=attachment")),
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
        let (mut client, server) = tokio::io::duplex(4096);
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: media.example.com\r\n\r\n")
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        assert!(
            serve_connection(server, Arc::new(verifier()))
                .await
                .is_err()
        );
    }
}
