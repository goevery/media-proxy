//! Authenticated, streaming object reads over the Cloud Storage XML API.

use crate::server::AuthorizedDelivery;
use google_cloud_auth::credentials::{CacheableResource, Credentials};
use hyper::body::Bytes;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::header::{ACCEPT_ENCODING, AUTHORIZATION, HeaderMap, RANGE};
use reqwest::{Response, StatusCode};
use std::num::NonZeroU64;
use std::ops::Range;
use std::time::{Duration, SystemTime};
use tokio::time::timeout;

const ENDPOINT: &str = "https://storage.googleapis.com";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const OBJECT_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(crate) struct Client {
    http: reqwest::Client,
    credentials: Credentials,
    endpoint: String,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "Raw range handling is not wired yet")
)]
#[derive(Clone, Copy)]
pub(crate) enum ByteRange {
    Closed { first: u64, last: u64 },
    From(u64),
    Suffix(u64),
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "HTTP handlers do not consume object metadata yet")
)]
pub(crate) struct ObjectRead {
    pub(crate) generation: NonZeroU64,
    pub(crate) last_modified: SystemTime,
    pub(crate) size: u64,
    /// The portion returned by this read, with an exclusive end.
    pub(crate) bytes: Range<u64>,
    remaining: u64,
    response: Response,
}

/// Never retain upstream error messages, request URLs or response payloads.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Error {
    NotFound,
    Unsatisfiable { size: Option<u64> },
    UnsupportedEncoding,
    Timeout,
    Upstream,
}

impl Client {
    pub(crate) fn new(credentials: Credentials) -> Result<Self, &'static str> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| "failed to initialize Google Cloud Storage HTTP client")?;

        Ok(Self {
            http,
            credentials,
            endpoint: ENDPOINT.to_owned(),
        })
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "HTTP handlers do not read storage yet")
    )]
    pub(crate) async fn read(
        &self,
        delivery: &AuthorizedDelivery<'_>,
        range: Option<ByteRange>,
        generation: Option<NonZeroU64>,
    ) -> Result<ObjectRead, Error> {
        let (bucket, object) = delivery.object();

        // URL parsers resolve standalone dot segments. Neither is a valid GCS object.
        if matches!(object, "." | "..") {
            return Err(Error::NotFound);
        }

        let object = utf8_percent_encode(object, OBJECT_ESCAPE);
        let mut url = format!("{}/{bucket}/{object}", self.endpoint);
        if let Some(version) = generation {
            url.push_str(&format!("?generation={version}"));
        }

        // Ask GCS for the stored bytes, even for gzip objects. We reject encoded
        // objects rather than letting transcoding change the bytes or ignore Range.
        let mut request = self.http.get(url).header(ACCEPT_ENCODING, "gzip");
        if let Some(range) = range {
            request = request.header(RANGE, range.header());
        }

        let response = timeout(HEADER_TIMEOUT, self.send(request))
            .await
            .map_err(|_| Error::Timeout)??;

        ObjectRead::from_response(response, range, generation)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Response, Error> {
        let headers = self
            .credentials
            .headers(Default::default())
            .await
            .map_err(|_| Error::Upstream)?;
        let CacheableResource::New { data, .. } = headers else {
            return Err(Error::Upstream);
        };

        if data.get(AUTHORIZATION).is_none_or(|value| value.is_empty()) {
            return Err(Error::Upstream);
        }

        request.headers(data).send().await.map_err(transport_error)
    }
}

impl ObjectRead {
    /// Only time a read while the consumer is asking for more bytes.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "HTTP handlers do not stream object bytes yet")
    )]
    pub(crate) async fn chunk(&mut self) -> Result<Option<Bytes>, Error> {
        let chunk = timeout(READ_TIMEOUT, self.response.chunk())
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(transport_error)?;

        if let Some(bytes) = &chunk {
            self.remaining = self
                .remaining
                .checked_sub(bytes.len() as u64)
                .ok_or(Error::Upstream)?;
        } else if self.remaining != 0 {
            return Err(Error::Upstream);
        }

        Ok(chunk)
    }

    fn from_response(
        response: Response,
        range: Option<ByteRange>,
        requested_generation: Option<NonZeroU64>,
    ) -> Result<Self, Error> {
        let headers = response.headers();
        match (response.status(), range) {
            (StatusCode::OK, None) | (StatusCode::PARTIAL_CONTENT, Some(_)) => {}
            (StatusCode::NOT_FOUND, _) if requested_generation.is_none() => {
                return Err(Error::NotFound);
            }
            (StatusCode::RANGE_NOT_SATISFIABLE, Some(requested)) => {
                let size = header(headers, "content-range")?
                    .map(|s| decimal(s.strip_prefix("bytes */").ok_or(Error::Upstream)?))
                    .transpose()?;

                if size.is_some_and(|n| requested.resolve(n).is_some()) {
                    return Err(Error::Upstream);
                }

                return Err(Error::Unsatisfiable { size });
            }
            (StatusCode::GATEWAY_TIMEOUT | StatusCode::REQUEST_TIMEOUT, _) => {
                return Err(Error::Timeout);
            }
            _ => return Err(Error::Upstream),
        }

        for name in ["content-encoding", "x-goog-stored-content-encoding"] {
            if header(headers, name)?.is_some_and(|s| !s.eq_ignore_ascii_case("identity")) {
                return Err(Error::UnsupportedEncoding);
            }
        }

        let generation = decimal(header(headers, "x-goog-generation")?.ok_or(Error::Upstream)?)?;
        let generation = NonZeroU64::new(generation).ok_or(Error::Upstream)?;
        if requested_generation.is_some_and(|value| value != generation) {
            return Err(Error::Upstream);
        }

        let date = header(headers, "last-modified")?.ok_or(Error::Upstream)?;
        let last_modified = httpdate::parse_http_date(date).map_err(|_| Error::Upstream)?;
        let (size, bytes) = response_range(headers, range)?;

        Ok(Self {
            generation,
            last_modified,
            size,
            remaining: bytes.end - bytes.start,
            bytes,
            response,
        })
    }
}

impl ByteRange {
    fn header(self) -> String {
        match self {
            Self::Closed { first, last } => format!("bytes={first}-{last}"),
            Self::From(first) => format!("bytes={first}-"),
            Self::Suffix(count) => format!("bytes=-{count}"),
        }
    }

    fn resolve(self, size: u64) -> Option<Range<u64>> {
        let bytes = match self {
            Self::Closed { first, last } => first..last.saturating_add(1).min(size),
            Self::From(first) => first..size,
            Self::Suffix(count) => size.saturating_sub(count)..size,
        };

        (!bytes.is_empty()).then_some(bytes)
    }
}

fn response_range(
    headers: &HeaderMap,
    requested: Option<ByteRange>,
) -> Result<(u64, Range<u64>), Error> {
    let length = header(headers, "content-length")?
        .map(decimal)
        .transpose()?;
    let stored = header(headers, "x-goog-stored-content-length")?
        .map(decimal)
        .transpose()?;
    let content_range = header(headers, "content-range")?;

    match (requested, content_range) {
        (None, None) => {
            let size = length.or(stored).ok_or(Error::Upstream)?;
            if stored.is_some_and(|n| n != size) {
                return Err(Error::Upstream);
            }

            Ok((size, 0..size))
        }
        (Some(requested), Some(value)) => {
            let (span, total) = value.split_once('/').ok_or(Error::Upstream)?;
            let size = decimal(total)?;
            let bytes = requested.resolve(size).ok_or(Error::Upstream)?;
            if span != format!("bytes {}-{}", bytes.start, bytes.end - 1)
                || stored.is_some_and(|n| n != size)
                || length.is_some_and(|n| n != bytes.end - bytes.start)
            {
                return Err(Error::Upstream);
            }

            Ok((size, bytes))
        }
        _ => Err(Error::Upstream),
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(Error::Upstream);
    }

    value
        .map(|v| v.to_str().map_err(|_| Error::Upstream))
        .transpose()
}

fn decimal(value: &str) -> Result<u64, Error> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Upstream);
    }

    value.parse().map_err(|_| Error::Upstream)
}

fn transport_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Upstream
    }
}

#[cfg(test)]
mod tests;
