use crate::delivery::{DeliveryRequest, ParseError};
use hyper::header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use hyper::{Method, Request, Response, StatusCode, server::conn::http2, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::convert::Infallible;
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) async fn serve_connection(
    stream: impl AsyncRead + AsyncWrite + Unpin,
) -> hyper::Result<()> {
    let handler = service_fn(|request| std::future::ready(Ok::<_, Infallible>(handle(request))));
    http2::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), handler)
        .await
}

fn handle<B>(request: Request<B>) -> Response<String> {
    let mut response = Response::builder()
        .header(CACHE_CONTROL, "private, no-store")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff");

    let (status, body) = if request.method() == Method::GET {
        match DeliveryRequest::parse(request.uri().path()) {
            Ok(_) => (
                StatusCode::NOT_IMPLEMENTED,
                r#"{"error":"not_implemented"}"#,
            ),
            Err(ParseError::NotDelivery) => (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
            Err(ParseError::InvalidPath) => {
                (StatusCode::BAD_REQUEST, r#"{"error":"invalid_path"}"#)
            }
            Err(ParseError::Unacceptable) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                r#"{"error":"unacceptable_delivery"}"#,
            ),
        }
    } else {
        response = response.header(ALLOW, "GET");
        (
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"error":"method_not_allowed"}"#,
        )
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

    #[test]
    fn delivery_routes_return_only_the_placeholder() {
        for path in [
            "/photos/cGhvdG8uanBn/raw",
            "/photos/cGhvdG8uanBn/raw/disposition=attachment",
            "/photos/cGhvdG8uanBn/image/width=320,format=webp?Expires=123&KeyName=test&Signature=secret",
        ] {
            let response = handle(Request::get(path).body(()).unwrap());
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED, "{path}");
            assert_eq!(response.body(), r#"{"error":"not_implemented"}"#);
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
            let response = handle(Request::get(path).body(()).unwrap());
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
            "/photos/cGhvdG8uanBn/image/format=jpg?Signature=secret",
            "/photos/cGhvdG8uanBn/image/width=320?format=webp",
            "/photos/cGhvdG8uanBn/raw/filename=Li4",
        ] {
            let response = handle(Request::get(path).body(()).unwrap());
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
            let response = handle(Request::get(path).body(()).unwrap());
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
            let response = handle(request);
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[ALLOW], "GET");
            assert_eq!(response.body().is_empty(), method == Method::HEAD);
        }
    }

    #[tokio::test]
    async fn accepts_cleartext_http2() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(serve_connection(server));
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(client))
                .await
                .unwrap();
        tokio::spawn(connection);
        let request = Request::get("http://media.example.com/photos/cGhvdG8uanBn/raw")
            .body(String::new())
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        assert_eq!(response.version(), hyper::Version::HTTP_2);
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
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
        assert!(serve_connection(server).await.is_err());
    }
}
