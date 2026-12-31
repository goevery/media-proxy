//! Measurements owned by one HTTP/2 stream. Freeze durations before enqueueing
//! so time spent waiting for the log writer is never charged to a request.

use super::timing::{Timing, milliseconds};
use super::{Event, Logger, Severity};
use crate::server::StreamError;
use crate::transformation::{ImageFormat, InputFormat};
use hyper::{HeaderMap, Method, StatusCode};
use serde::{Serialize, Serializer};
use std::time::Duration;
use tokio::time::Instant;

pub(crate) struct RequestLog {
    started: Instant,
    method: Option<&'static str>,
    trace: Option<Trace>,
    status: Option<StatusCode>,
    headers_after: Option<Duration>,
    pub(crate) storage_reads: Option<u8>,
    pub(crate) image: Option<ImageMeasurements>,
    pub(crate) error_reason: Option<&'static str>,
    pub(crate) response_bytes: u64,
    pub(crate) body_wait: Timing,
    pub(crate) write_wait: Timing,
}

#[derive(Serialize)]
pub(crate) struct ImageMeasurements {
    output_format: ImageFormat,
    #[serde(rename = "queue_ms")]
    pub(crate) queue: Timing,
    #[serde(rename = "download_ms", skip_serializing_if = "Timing::unstarted")]
    pub(crate) download: Timing,
    #[serde(rename = "processing_ms", skip_serializing_if = "Timing::unstarted")]
    pub(crate) processing: Timing,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) input_bytes: Option<usize>,
    #[serde(flatten)]
    result: Option<ImageResult>,
}

#[derive(Serialize)]
struct ImageResult {
    input_format: InputFormat,
    result_width: u32,
    result_height: u32,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "lowercase")]
enum Operation {
    Raw {
        storage_reads: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        body_wait_ms: Option<f64>,
    },
    Image(ImageMeasurements),
}

#[derive(Serialize)]
pub(super) struct Summary {
    #[serde(rename = "httpRequest")]
    http: HttpRequest,
    #[serde(flatten)]
    trace: Option<Trace>,
    #[serde(flatten)]
    operation: Option<Operation>,
    #[serde(flatten)]
    outcome: Outcome,
    response_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    write_wait_ms: Option<f64>,
}

#[derive(Serialize)]
#[serde(tag = "protocol", rename = "HTTP/2")]
struct HttpRequest {
    #[serde(rename = "requestMethod", skip_serializing_if = "Option::is_none")]
    method: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(serialize_with = "seconds")]
    latency: Duration,
}

#[derive(Serialize)]
struct Trace {
    #[serde(rename = "logging.googleapis.com/trace", serialize_with = "trace_id")]
    id: u128,
    #[serde(rename = "logging.googleapis.com/trace_sampled")]
    sampled: bool,
}

#[derive(Serialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "lowercase")]
enum Outcome {
    Completed,
    Rejected(&'static str),
    Failed(&'static str),
    Interrupted(&'static str),
    Cancelled(&'static str),
}

impl RequestLog {
    pub(crate) fn start(method: &Method, headers: &HeaderMap) -> Self {
        let started = Instant::now();
        // Extension methods can contain arbitrary recipient-supplied text.
        let method = [
            "GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PATCH", "CONNECT", "TRACE", "QUERY",
        ]
        .into_iter()
        .find(|&known| known == method.as_str());

        Self {
            started,
            method,
            trace: Trace::parse(headers),
            status: None,
            headers_after: None,
            storage_reads: None,
            image: None,
            error_reason: None,
            response_bytes: 0,
            body_wait: Timing::default(),
            write_wait: Timing::default(),
        }
    }

    pub(crate) fn headers_sent(&mut self, status: StatusCode) {
        self.status = Some(status);
        self.headers_after = Some(self.started.elapsed());
    }
}

impl ImageMeasurements {
    pub(crate) fn new(output_format: ImageFormat) -> Self {
        Self {
            output_format,
            queue: Timing::default(),
            download: Timing::default(),
            processing: Timing::default(),
            input_bytes: None,
            result: None,
        }
    }

    pub(crate) fn encoded(&mut self, input_format: InputFormat, width: u32, height: u32) {
        self.result = Some(ImageResult {
            input_format,
            result_width: width,
            result_height: height,
        });
    }
}

impl Logger {
    pub(crate) fn request(&self, log: RequestLog, result: Result<(), StreamError>) {
        let http = HttpRequest {
            method: log.method,
            status: log.status.map(|status| status.as_u16()),
            latency: log.started.elapsed(),
        };
        let operation = match log.storage_reads {
            Some(storage_reads) => Some(Operation::Raw {
                storage_reads,
                body_wait_ms: log
                    .status
                    .filter(StatusCode::is_success)
                    .map(|_| milliseconds(log.body_wait.elapsed())),
            }),
            None => log.image.map(Operation::Image),
        };
        let summary = Summary {
            http,
            trace: log.trace,
            operation,
            outcome: Outcome::classify(result, log.status, log.error_reason),
            response_bytes: log.response_bytes,
            headers_ms: log.headers_after.map(milliseconds),
            write_wait_ms: log.status.map(|_| milliseconds(log.write_wait.elapsed())),
        };

        self.submit(Event::Request(summary));
    }
}

impl Summary {
    pub(super) fn severity(&self) -> Severity {
        match self.outcome {
            Outcome::Completed | Outcome::Cancelled(_) => Severity::Info,
            Outcome::Rejected(_) if self.http.status == Some(503) => Severity::Warning,
            Outcome::Rejected(_) => Severity::Info,
            Outcome::Failed(_) if self.http.status == Some(504) => Severity::Warning,
            Outcome::Failed(_) => Severity::Error,
            Outcome::Interrupted(_) => Severity::Warning,
        }
    }
}

impl Outcome {
    fn classify(
        result: Result<(), StreamError>,
        status: Option<StatusCode>,
        reason: Option<&'static str>,
    ) -> Self {
        // A stream failure takes precedence over the response we intended to send.
        match result {
            Err(StreamError::PeerReset) => Self::Cancelled("peer_reset"),
            Err(StreamError::Transport) if status.is_none() => Self::Failed("transport_error"),
            Err(StreamError::Transport) => Self::Interrupted("transport_error"),
            Err(StreamError::Storage) => Self::Interrupted("storage_failure"),
            Err(StreamError::StorageTimeout) => Self::Interrupted("storage_timeout"),
            Err(StreamError::WriteTimeout) => Self::Interrupted("write_timeout"),
            Err(StreamError::TransformationDeadline) => {
                Self::Interrupted("transformation_deadline")
            }
            Ok(()) => match (status, reason) {
                (Some(status), Some(reason))
                    if status.is_client_error() || status == StatusCode::SERVICE_UNAVAILABLE =>
                {
                    Self::Rejected(reason)
                }
                (_, Some(reason)) => Self::Failed(reason),
                (_, None) => Self::Completed,
            },
        }
    }
}

impl Trace {
    fn parse(headers: &HeaderMap) -> Option<Self> {
        let mut values = headers.get_all("traceparent").iter();
        let value = values.next()?;
        if values.next().is_some() || value.as_bytes().len() != 55 {
            return None;
        }

        // W3C version 00: lowercase hex, nonzero trace and parent IDs. The
        // incoming span belongs to the caller, not to this origin.
        let value = value.to_str().ok()?.strip_prefix("00-")?;
        let (id, rest) = value.split_once('-')?;
        let (parent, flags) = rest.split_once('-')?;
        if !hex(id, 32) || !hex(parent, 16) || !hex(flags, 2) || parent == "0000000000000000" {
            return None;
        }

        let id = u128::from_str_radix(id, 16).ok()?;
        let sampled = u8::from_str_radix(flags, 16).ok()? & 1 != 0;

        (id != 0).then_some(Self { id, sampled })
    }
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn trace_id<S: Serializer>(id: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{id:032x}"))
}

fn seconds<S: Serializer>(elapsed: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!(
        "{}.{:09}s",
        elapsed.as_secs(),
        elapsed.subsec_nanos()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::CapturedLogs;
    use tokio::time::advance;

    #[test]
    fn traceparent_requires_version_00_and_nonzero_lowercase_hex_identifiers() {
        let parse = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("traceparent", value.parse().unwrap());

            Trace::parse(&headers)
        };

        for value in [
            "ff-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-01",
            "01-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-01",
            "00-00000000000000000000000000000000-7a2190356c3fc94b-01",
            "00-105445aa7843bc8bf206b12000100000-0000000000000000-01",
            "00-105445AA7843bc8bf206b12000100000-7a2190356c3fc94b-01",
            "00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94z-01",
            "00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-+1",
            "00-105445aa7843bc8bf206b1200010000-07a2190356c3fc94b-01",
            "00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-01-extra",
        ] {
            assert!(parse(value).is_none(), "{value}");
        }

        for (flags, sampled) in [("02", false), ("03", true)] {
            let value = format!("00-105445aa7843bc8bf206b12000100000-7a2190356c3fc94b-{flags}");
            assert_eq!(parse(&value).unwrap().sampled, sampled);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transport_failures_depend_on_committed_headers_and_exclude_writer_delay() {
        let (log, entries) = CapturedLogs::channel();
        for (committed, outcome, severity) in
            [(false, "failed", "ERROR"), (true, "interrupted", "WARNING")]
        {
            let mut request = RequestLog::start(&Method::GET, &HeaderMap::new());
            advance(Duration::from_micros(1250)).await;
            if committed {
                request.headers_sent(StatusCode::OK);
            }

            advance(Duration::from_nanos(1_000_000_003)).await;
            log.request(request, Err(StreamError::Transport));
            advance(Duration::from_secs(5)).await;

            let record = entries.take();
            assert_eq!(record["outcome"], outcome);
            assert_eq!(record["severity"], severity);
            assert_eq!(record["reason"], "transport_error");
            assert_eq!(record["httpRequest"]["latency"], "1.001250003s");
            assert_eq!(record["headers_ms"].as_f64(), committed.then_some(1.25));
        }
    }
}
