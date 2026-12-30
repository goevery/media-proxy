use super::*;

#[tokio::test]
async fn authorizes_each_request_on_the_same_h2c_connection() {
    let (server, storage) = origin().await;
    let mut sender = h2c(server, 65535).await;
    let signed = format!("{RAW}?{QUERY}");
    let forwarded = Request::get(RAW)
        .header("x-client-request-url", signed.replace("http:", "https:"))
        .header("origin", "https://example.org")
        .body(())
        .unwrap();

    for request in [raw(), forwarded] {
        let (_, response) = tokio::join!(
            object(&storage, "/private-media/photo.jpg", JPEG.len(), JPEG),
            get(&mut sender, request)
        );
        assert_eq!(response.version(), hyper::Version::HTTP_2);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[VARY], "Origin");
        assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
        assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(response.headers()[CONTENT_TYPE], "image/jpeg");
        assert_eq!(
            response.headers()[CONTENT_DISPOSITION],
            r#"inline; filename="photo.jpg""#
        );
        assert_eq!(response.headers()[CONTENT_LENGTH], JPEG.len().to_string());
        assert_eq!(response.headers()[LAST_MODIFIED], DATE);
        let etag = response.headers()[ETAG].to_str().unwrap();
        assert!(etag.starts_with('"') && etag.ends_with('"'));
        assert!(!etag.contains("photo"));
        assert_eq!(response.collect().await.unwrap().to_bytes(), JPEG);

        for url in [
            RAW.to_owned(),
            signed.replace("/raw", "/raw/disposition:attachment"),
        ] {
            let request = Request::get(url).body(()).unwrap();
            let denied = get(&mut sender, request).await;
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert_eq!(denied.headers()[VARY], "Origin");
        }
    }
}

#[tokio::test]
async fn verifies_before_parsing_resolving_or_contacting_storage() {
    let (server, storage) = origin().await;
    let checks = async {
        for path in [
            "/",
            "/info",
            "/livez",
            "/readyz",
            "/photos/cGhvdG8uanBn/other",
            "/photos/cGhvdG8uanBn/original",
            "/unknown/YQ/raw",
            "/unknown/YQ/image/format:webp",
            "/private-media/YQ/raw",
        ] {
            let response = server.handle(signed(path), before_expiry()).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(bytes(response).await, r#"{"error":"not_found"}"#);
        }

        for path in [
            "//cGhvdG8uanBn/raw",
            "/unknown//raw",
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
            let response = server.handle(signed(path), before_expiry()).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(bytes(response).await, r#"{"error":"invalid_path"}"#);
        }

        for path in [
            "/unknown/YQ/image/width:8193,format:jpeg",
            "/photos/cGhvdG8uanBn/image/width:8193,format:jpeg",
            "/photos/cGhvdG8uanBn/image/format:webp,filename:cGhvdG8uanBn",
        ] {
            let response = server.handle(signed(path), before_expiry()).await;
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(
                bytes(response).await,
                r#"{"error":"unacceptable_delivery"}"#
            );
        }

        for path in [
            "/photos/cGhvdG8uanBn/image/format:jpeg",
            "/photos/cGhvdG8uanBn/image/width:320,format:webp,disposition:attachment",
        ] {
            let response = server.handle(signed(path), before_expiry()).await;
            assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
            assert_eq!(bytes(response).await, r#"{"error":"not_implemented"}"#);
        }

        for path in [
            "/",
            "/unknown",
            "/unknown/YQ/raw",
            "/private-media/YQ/raw",
            "/photos//raw",
            "/photos/cGhvdG8uanBn/image/width:8193,format:jpeg",
            "/photos/cGhvdG8uanBn/image/format:jpg?Signature=secret",
            "/photos/cGhvdG8uanBn/image/width:320?format=webp",
            "/photos/cGhvdG8uanBn/raw",
            "/photos/cGhvdG8uanBn/raw/disposition:attachment",
            "/photos/cGhvdG8uanBn/raw?Expires=123&KeyName=test&Signature=secret",
        ] {
            let request = Request::get(path)
                .header("host", "media.example.com")
                .header("range", "bytes=0-1")
                .header("if-none-match", "*")
                .body(())
                .unwrap();
            let response = server.handle(request, before_expiry()).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(response.headers()[VARY], "Origin");
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
            assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(bytes(response).await, r#"{"error":"forbidden"}"#);
        }
    };

    tokio::select! {
        _ = checks => (),
        _ = storage.accept() => panic!("unexpected storage access"),
    }
}

#[test]
fn checks_expiry_at_the_start_of_each_request() {
    let server = server("http://127.0.0.1:0");
    let expiry = SystemTime::UNIX_EPOCH + Duration::from_secs(EXPIRES);
    assert!(
        server
            .authorize(&raw(), expiry - Duration::from_nanos(1))
            .is_ok()
    );
    for now in [expiry, SystemTime::UNIX_EPOCH - Duration::from_secs(1)] {
        assert!(matches!(
            server.authorize(&raw(), now),
            Err(HttpError::Forbidden)
        ));
    }
}

#[tokio::test]
async fn only_get_is_supported() {
    let server = server("http://127.0.0.1:0");
    for method in [Method::HEAD, Method::POST, Method::OPTIONS] {
        let request = Request::builder()
            .method(&method)
            .uri("/photos/cGhvdG8uanBn/raw")
            .body(())
            .unwrap();
        let response = server.handle(request, before_expiry()).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[ALLOW], "GET");
        assert_eq!(bytes(response).await.is_empty(), method == Method::HEAD);
    }
}

#[tokio::test]
async fn rejects_http1_instead_of_negotiating_a_fallback() {
    let (mut client, stream) = tokio::io::duplex(4096);
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: media.example.com\r\n\r\n")
        .await
        .unwrap();
    client.shutdown().await.unwrap();

    assert!(
        server("http://127.0.0.1:0")
            .serve_connection(stream, before_expiry)
            .await
            .is_err()
    );
}
