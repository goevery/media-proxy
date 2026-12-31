use crate::delivery::{DeliveryRequest, ParseError};
use crate::logging::{ImageMeasurements, Logger, RequestLog};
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
    task::Poll,
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};

// Leave one second of Cloud Run's ten-second shutdown window for process exit.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(9);
const WRITE_INACTIVITY: Duration = Duration::from_secs(30);

pub(crate) type Body = UnsyncBoxBody<Bytes, gcs::Error>;
pub(crate) type DeliveryResult = Result<Response<Body>, HttpError>;

/// Internal response extension for writes that share an absolute deadline.
#[derive(Clone, Copy)]
pub(crate) struct WriteDeadline(pub(crate) Instant);

#[derive(Debug)]
pub(crate) enum HttpError {
    InvalidPath,
    Forbidden,
    NotFound,
    MethodNotAllowed,
    Unsatisfiable { size: u64 },
    Unacceptable,
    UnsupportedEncoding,
    UnsupportedFormat,
    InputTooLarge,
    InvalidImage,
    ImageLimit,
    OutputTooLarge,
    Processing,
    Internal,
    Storage,
    RawFull,
    QueueFull,
    QueueTimeout,
    StorageTimeout,
    TransformationDeadline,
}

/// The response could not be sent in full, even if headers were committed.
pub(crate) enum StreamError {
    PeerReset,
    Transport,
    Storage,
    StorageTimeout,
    WriteTimeout,
    TransformationDeadline,
}

pub(crate) struct Server {
    verifier: Verifier,
    buckets: HashMap<String, String>,
    storage: gcs::Client,
    raw: raw::Handler,
    image: image::Handler,
    log: Logger,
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
        image: image::Handler,
        log: Logger,
    ) -> Self {
        Self {
            verifier,
            buckets,
            storage,
            raw,
            image,
            log,
        }
    }

    pub(crate) async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        now: fn() -> SystemTime,
        terminate: impl Future,
    ) -> Result<(), &'static str> {
        // Each connection holds one receiver until it finishes draining.
        let (shutdown, _) = watch::channel(());
        tokio::pin!(terminate);

        loop {
            let (stream, _) = tokio::select! {
                biased;
                _ = &mut terminate => break,
                accepted = listener.accept() => accepted.map_err(|_| "failed to accept TCP connection")?,
            };

            let server = Arc::clone(&self);
            let log = self.log.clone();
            let mut stop = shutdown.subscribe();
            tokio::spawn(async move {
                if server
                    .serve_connection(stream, now, stop.changed())
                    .await
                    .is_err()
                {
                    log.connection_failed();
                }
            });
        }

        drop(listener);
        shutdown.send_replace(());
        let _ = timeout(DRAIN_TIMEOUT, shutdown.closed()).await;

        Ok(())
    }

    async fn serve_connection(
        self: Arc<Self>,
        stream: impl AsyncRead + AsyncWrite + Unpin,
        now: impl Fn() -> SystemTime,
        shutdown: impl Future,
    ) -> Result<(), h2::Error> {
        // Drive h2 directly: Hyper stops polling the body when the peer's
        // window closes, so a timer inside the body cannot cancel a stalled write.
        let handshake = h2::server::Builder::new()
            .max_concurrent_streams(200)
            .max_header_list_size(16 * 1024)
            .initial_connection_window_size(1024 * 1024)
            .initial_window_size(1024 * 1024)
            .handshake(stream);
        tokio::pin!(shutdown);
        let mut connection = tokio::select! {
            biased;
            _ = &mut shutdown => return Ok(()),
            connection = handshake => connection?,
        };

        // Keep driving h2 after GOAWAY so in-flight streams can finish.
        let mut draining = false;
        loop {
            let incoming = tokio::select! {
                biased;
                _ = &mut shutdown, if !draining => {
                    connection.graceful_shutdown();
                    draining = true;
                    continue;
                }
                incoming = connection.accept() => incoming,
            };
            let Some(incoming) = incoming else {
                return Ok(());
            };

            let (request, reply) = incoming?;
            let now = now();
            let mut log = RequestLog::start(request.method(), request.headers());
            let server = Arc::clone(&self);

            tokio::spawn(async move {
                let result = server.serve_stream(request, reply, now, &mut log).await;
                server.log.request(log, result);
            });
        }
    }

    async fn serve_stream(
        &self,
        request: Request<h2::RecvStream>,
        mut reply: SendResponse<Bytes>,
        now: SystemTime,
        log: &mut RequestLog,
    ) -> Result<(), StreamError> {
        // Prefer an observed cancellation over a response ready in the same poll.
        let response = tokio::select! {
            biased;
            reset = poll_fn(|cx| reply.poll_reset(cx)) => return Err(StreamError::reset(reset.ok())),
            response = self.respond(request, now, log) => response,
        };

        let (mut head, body) = response.into_parts();
        let deadline = head.extensions.remove::<WriteDeadline>();
        let date = httpdate::fmt_http_date(SystemTime::now());
        head.headers
            .insert(DATE, HeaderValue::from_str(&date).expect("valid HTTP date"));

        let status = head.status;
        let empty = body.is_end_stream();
        let stream = reply.send_response(Response::from_parts(head, ()), empty)?;
        log.headers_sent(status);
        if empty {
            return Ok(());
        }

        write_body(stream, body, deadline, log).await
    }

    async fn respond<B>(
        &self,
        request: Request<B>,
        now: SystemTime,
        log: &mut RequestLog,
    ) -> Response<Body> {
        let result = match self.authorize(&request, now) {
            Ok(delivery) => match delivery.request().transformation {
                None => {
                    let reads = log.storage_reads.insert(0);
                    self.raw
                        .serve(delivery, request.headers(), &self.storage, reads)
                        .await
                }
                Some(transformation) => {
                    let measurements = log
                        .image
                        .insert(ImageMeasurements::new(transformation.format));
                    self.image
                        .serve(delivery, &self.storage, measurements)
                        .await
                }
            },
            Err(error) => Err(error),
        };

        let mut response = result.unwrap_or_else(|error| {
            let (response, reason) = error.response(request.method());
            log.error_reason = Some(reason);

            response
        });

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

pub(crate) fn full_body(bytes: Bytes) -> Body {
    Full::new(bytes)
        .map_err(|never| match never {})
        .boxed_unsync()
}

async fn write_body(
    mut stream: SendStream<Bytes>,
    mut body: Body,
    deadline: Option<WriteDeadline>,
    log: &mut RequestLog,
) -> Result<(), StreamError> {
    loop {
        // Waiting for storage is not client inactivity. A reset still cancels
        // the pending read and drops the body's admission permit immediately.
        let frame = tokio::select! {
            biased;
            reset = poll_fn(|cx| stream.poll_reset(cx)) => return Err(StreamError::reset(reset.ok())),
            frame = log.body_wait.wait(body.frame()) => frame,
        };
        let mut data = match frame {
            None => {
                stream.send_data(Bytes::new(), true)?;

                return Ok(());
            }
            Some(Ok(frame)) => frame.into_data().expect("origin bodies only emit data"),
            Some(Err(error)) => {
                stream.send_reset(Reason::INTERNAL_ERROR);

                return Err(match error {
                    gcs::Error::Timeout => StreamError::StorageTimeout,
                    _ => StreamError::Storage,
                });
            }
        };

        stream.reserve_capacity(data.len());
        while !data.is_empty() {
            let capacity = write_capacity(&mut stream, deadline, log).await?;
            let size = capacity.min(data.len());
            stream.send_data(data.split_to(size), false)?;
            log.response_bytes += size as u64;
        }
    }
}

async fn write_capacity(
    stream: &mut SendStream<Bytes>,
    deadline: Option<WriteDeadline>,
    log: &mut RequestLog,
) -> Result<usize, StreamError> {
    // Partial writes renew Raw's inactivity timer, never an image deadline.
    let until = match deadline {
        Some(WriteDeadline(at)) => at,
        None => Instant::now() + WRITE_INACTIVITY,
    };
    let capacity = poll_fn(|cx| match stream.poll_capacity(cx) {
        Poll::Ready(Some(available)) => Poll::Ready(available.map_err(StreamError::from)),
        // A closed send side yields no capacity. Check whether the peer cancelled.
        Poll::Ready(None) => Poll::Ready(Err(match stream.poll_reset(cx) {
            Poll::Ready(reset) => StreamError::reset(reset.ok()),
            Poll::Pending => StreamError::Transport,
        })),
        Poll::Pending => Poll::Pending,
    });

    tokio::select! {
        biased;
        _ = sleep_until(until) => {
            stream.send_reset(Reason::CANCEL);
            Err(if deadline.is_some() {
                StreamError::TransformationDeadline
            } else {
                StreamError::WriteTimeout
            })
        }
        result = log.write_wait.wait(capacity) => result,
    }
}

impl StreamError {
    fn reset(reason: Option<Reason>) -> Self {
        match reason {
            Some(Reason::CANCEL | Reason::NO_ERROR) => Self::PeerReset,
            _ => Self::Transport,
        }
    }
}

impl From<h2::Error> for StreamError {
    fn from(error: h2::Error) -> Self {
        if error.is_remote() && error.is_reset() {
            Self::reset(error.reason())
        } else {
            Self::Transport
        }
    }
}

impl HttpError {
    fn response(self, method: &Method) -> (Response<Body>, &'static str) {
        let (status, code) = match self {
            Self::InvalidPath => (StatusCode::BAD_REQUEST, "invalid_path"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::MethodNotAllowed => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            Self::Unsatisfiable { .. } => {
                (StatusCode::RANGE_NOT_SATISFIABLE, "range_not_satisfiable")
            }
            Self::Unacceptable
            | Self::UnsupportedEncoding
            | Self::UnsupportedFormat
            | Self::InputTooLarge
            | Self::InvalidImage
            | Self::ImageLimit
            | Self::OutputTooLarge
            | Self::Processing => (StatusCode::UNPROCESSABLE_ENTITY, "unacceptable_delivery"),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
            Self::Storage => (StatusCode::BAD_GATEWAY, "storage_failure"),
            Self::RawFull | Self::QueueFull | Self::QueueTimeout => {
                (StatusCode::SERVICE_UNAVAILABLE, "overloaded")
            }
            Self::StorageTimeout | Self::TransformationDeadline => {
                (StatusCode::GATEWAY_TIMEOUT, "timeout")
            }
        };

        // Keep operational distinctions out of public HTTP error bodies.
        let reason = match self {
            Self::UnsupportedEncoding => "unsupported_encoding",
            Self::UnsupportedFormat => "unsupported_format",
            Self::InputTooLarge => "input_too_large",
            Self::InvalidImage => "invalid_image",
            Self::ImageLimit => "image_limit_exceeded",
            Self::OutputTooLarge => "output_too_large",
            Self::Processing => "processing_failure",
            Self::RawFull => "raw_capacity_exhausted",
            Self::QueueFull => "queue_full",
            Self::QueueTimeout => "queue_timeout",
            Self::StorageTimeout => "storage_timeout",
            Self::TransformationDeadline => "transformation_deadline",
            _ => code,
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

        let response = response
            .body(full_body(bytes))
            .expect("error headers are valid");

        (response, reason)
    }
}

impl From<gcs::Error> for HttpError {
    fn from(error: gcs::Error) -> Self {
        match error {
            gcs::Error::NotFound => Self::NotFound,
            gcs::Error::TooLarge => Self::InputTooLarge,
            gcs::Error::UnsupportedEncoding => Self::UnsupportedEncoding,
            gcs::Error::Timeout => Self::StorageTimeout,
            gcs::Error::Upstream | gcs::Error::Unsatisfiable { .. } => Self::Storage,
        }
    }
}

#[cfg(test)]
mod tests;
