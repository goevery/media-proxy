use crate::delivery::{DeliveryRequest, ParseError};
use crate::signed_url::Verifier;
use crate::{gcs, image, raw};
use h2::{Reason, SendStream, server::SendResponse};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::body::{Body as _, Bytes};
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, DATE, HeaderValue,
    RETRY_AFTER, VARY, X_CONTENT_TYPE_OPTIONS,
};
use hyper::{Method, Request, Response, StatusCode};
use std::{
    collections::HashMap,
    future::poll_fn,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

const WRITE_INACTIVITY: Duration = Duration::from_secs(30);

pub(crate) type Body = UnsyncBoxBody<Bytes, &'static str>;
pub(crate) type DeliveryResult = Result<Response<Body>, HttpError>;

pub(crate) enum HttpError {
    InvalidPath,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    Unsatisfiable { size: u64 },
    Unacceptable,
    NotImplemented,
    Storage,
    Overloaded,
    Timeout,
}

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
    pub(crate) fn request(&self) -> &DeliveryRequest<'_> {
        &self.request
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
        self: Arc<Self>,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        now: impl Fn() -> SystemTime,
    ) -> Result<(), h2::Error> {
        // Drive h2 directly: Hyper stops polling the body when the peer's
        // window closes, so a timer inside the body cannot cancel a stalled write.
        let mut connection = h2::server::Builder::new()
            .max_concurrent_streams(200)
            .max_header_list_size(16 * 1024)
            .initial_connection_window_size(1024 * 1024)
            .initial_window_size(1024 * 1024)
            .handshake(stream)
            .await?;

        while let Some(incoming) = connection.accept().await {
            let (request, reply) = incoming?;
            tokio::spawn(Arc::clone(&self).serve_stream(request, reply, now()));
        }

        Ok(())
    }

    async fn serve_stream(
        self: Arc<Self>,
        request: Request<h2::RecvStream>,
        mut reply: SendResponse<Bytes>,
        now: SystemTime,
    ) -> Result<(), h2::Error> {
        let response = tokio::select! {
            _ = poll_fn(|cx| reply.poll_reset(cx)) => return Ok(()),
            response = self.handle(request, now) => response,
        };
        let (mut head, body) = response.into_parts();
        let date = httpdate::fmt_http_date(SystemTime::now());
        head.headers
            .insert(DATE, HeaderValue::from_str(&date).expect("valid HTTP date"));

        let empty = body.is_end_stream();
        let stream = reply.send_response(Response::from_parts(head, ()), empty)?;
        if empty {
            return Ok(());
        }

        write_body(stream, body).await
    }

    async fn handle<B>(&self, request: Request<B>, now: SystemTime) -> Response<Body> {
        let result = match self.authorize(&request, now) {
            Ok(delivery) if delivery.request().is_raw() => {
                self.raw
                    .serve(delivery, request.headers(), &self.storage)
                    .await
            }
            Ok(delivery) => image::serve(delivery, &self.storage),
            Err(error) => Err(error),
        };

        let mut response = result.unwrap_or_else(|error| error.response(request.method()));
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        headers.insert(VARY, HeaderValue::from_static("Origin"));
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));

        response
    }

    fn authorize<'a, B>(
        &'a self,
        request: &'a Request<B>,
        now: SystemTime,
    ) -> Result<AuthorizedDelivery<'a>, HttpError> {
        if request.method() != Method::GET {
            return Err(HttpError::MethodNotAllowed);
        }

        let elapsed = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| HttpError::Forbidden)?;
        self.verifier
            .verify_at(request, elapsed.as_secs())
            .map_err(|_| HttpError::Forbidden)?;

        let request =
            DeliveryRequest::parse(request.uri().path()).map_err(|error| match error {
                ParseError::NotDelivery => HttpError::NotFound,
                ParseError::InvalidPath => HttpError::InvalidPath,
                ParseError::Unacceptable => HttpError::Unacceptable,
            })?;
        let bucket = self.buckets.get(request.alias).ok_or(HttpError::NotFound)?;

        Ok(AuthorizedDelivery { request, bucket })
    }
}

async fn write_body(mut stream: SendStream<Bytes>, mut body: Body) -> Result<(), h2::Error> {
    loop {
        // Waiting for storage is not client inactivity. A reset still cancels
        // the pending read and drops the body's admission permit immediately.
        let frame = tokio::select! {
            _ = poll_fn(|cx| stream.poll_reset(cx)) => return Ok(()),
            frame = body.frame() => frame,
        };
        let mut data = match frame {
            None => return stream.send_data(Bytes::new(), true),
            Some(Ok(frame)) => frame.into_data().expect("origin bodies only emit data"),
            Some(Err(_)) => {
                stream.send_reset(Reason::INTERNAL_ERROR);
                return Ok(());
            }
        };

        // Reserve only for bytes already in hand. Each partial write starts a
        // fresh wait, even if the window is smaller than a single GCS chunk.
        stream.reserve_capacity(data.len());
        while !data.is_empty() {
            let capacity = poll_fn(|cx| stream.poll_capacity(cx));
            let available = match timeout(WRITE_INACTIVITY, capacity).await {
                Ok(Some(capacity)) => capacity?,
                Ok(None) => return Ok(()),
                Err(_) => {
                    stream.send_reset(Reason::CANCEL);
                    return Ok(());
                }
            };

            let chunk = data.split_to(available.min(data.len()));
            stream.send_data(chunk, false)?;
        }
    }
}

impl HttpError {
    fn response(self, method: &Method) -> Response<Body> {
        let (status, code) = match self {
            Self::InvalidPath => (StatusCode::BAD_REQUEST, "invalid_path"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Self::Unsatisfiable { .. } => {
                (StatusCode::RANGE_NOT_SATISFIABLE, "range_not_satisfiable")
            }
            Self::Unacceptable => (StatusCode::UNPROCESSABLE_ENTITY, "unacceptable_delivery"),
            Self::NotImplemented => (StatusCode::NOT_IMPLEMENTED, "not_implemented"),
            Self::Storage => (StatusCode::BAD_GATEWAY, "storage_failure"),
            Self::Overloaded => (StatusCode::SERVICE_UNAVAILABLE, "overloaded"),
            Self::Timeout => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
        };

        let mut response = Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/json");
        if status == StatusCode::METHOD_NOT_ALLOWED {
            response = response.header(ALLOW, "GET");
        }

        if let Self::Unsatisfiable { size } = self {
            response = response.header(CONTENT_RANGE, format!("bytes */{size}"));
        }

        if status == StatusCode::SERVICE_UNAVAILABLE {
            response = response.header(RETRY_AFTER, "2");
        }

        let bytes = if method == Method::HEAD {
            Bytes::new()
        } else {
            Bytes::from(format!(r#"{{"error":"{code}"}}"#))
        };
        if !bytes.is_empty() {
            response = response.header(CONTENT_LENGTH, bytes.len());
        }

        let body = Full::new(bytes)
            .map_err(|never| match never {})
            .boxed_unsync();

        response.body(body).expect("error headers are valid")
    }
}

impl From<gcs::Error> for HttpError {
    fn from(error: gcs::Error) -> Self {
        match error {
            gcs::Error::NotFound => Self::NotFound,
            gcs::Error::UnsupportedEncoding => Self::Unacceptable,
            gcs::Error::Timeout => Self::Timeout,
            gcs::Error::Upstream | gcs::Error::Unsatisfiable { .. } => Self::Storage,
        }
    }
}

#[cfg(test)]
mod tests;
