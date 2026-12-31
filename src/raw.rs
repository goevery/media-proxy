//! Raw delivery and per-instance admission.

use crate::byte_range::ByteRange;
use crate::delivery::{DeliveryRequest, Disposition};
use crate::gcs::{self, Client, ObjectRead};
use crate::presentation::{self, PREFIX_BYTES};
use crate::server::{AuthorizedDelivery, Body, DeliveryResult, HttpError};
use async_stream::try_stream;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Bytes, Frame};
use hyper::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, LAST_MODIFIED,
};
use hyper::{HeaderMap, Response, StatusCode};
use sha2::{Digest, Sha256};
use std::{num::NonZeroU64, ops::Range, sync::Arc, time::SystemTime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(crate) struct Handler {
    permits: Arc<Semaphore>,
}

impl Handler {
    pub(crate) fn new(max_streams: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(max_streams)),
        }
    }

    pub(crate) async fn serve(
        &self,
        delivery: AuthorizedDelivery<'_>,
        headers: &HeaderMap,
        storage: &Client,
        storage_reads: &mut u8,
    ) -> DeliveryResult {
        debug_assert!(delivery.request().is_raw());

        let permit = Arc::clone(&self.permits)
            .try_acquire_owned()
            .map_err(|_| HttpError::RawFull)?;

        let requested = ByteRange::parse(headers);
        let mut object = read_start(storage, &delivery, requested, storage_reads).await?;
        let tag = etag(&delivery, object.generation);
        let mut response = Response::builder()
            .header(ACCEPT_RANGES, "bytes")
            .header(ETAG, &tag)
            .header(LAST_MODIFIED, httpdate::fmt_http_date(object.last_modified));

        if not_modified(headers, &tag, object.last_modified) {
            check_inline_eligibility(delivery.request(), &mut object).await?;

            return response
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::default())
                .map_err(|_| HttpError::Storage);
        }

        let range = requested.filter(|_| if_range_matches(headers, &tag, object.last_modified));
        let size = object.size;
        let response_range = if let Some(range) = range {
            let Some(resolved) = range.resolve(size) else {
                check_inline_eligibility(delivery.request(), &mut object).await?;

                return Err(HttpError::Unsatisfiable { size });
            };

            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                CONTENT_RANGE,
                format!("bytes {}-{}/{size}", resolved.start, resolved.end - 1),
            );

            resolved
        } else {
            0..size
        };

        let (prefix, remainder) = read_prefix(&mut object).await?;
        let presentation =
            presentation::raw(delivery.request(), &prefix).ok_or(HttpError::Unacceptable)?;

        // The first read starts at zero. Replay its bytes only if it covers the response.
        let replay = if response_range.end <= object.range.end {
            Some((prefix, remainder))
        } else {
            object = read_pinned(storage, &delivery, range, object, storage_reads).await?;
            None
        };

        response
            .header(CONTENT_LENGTH, response_range.end - response_range.start)
            .header(CONTENT_TYPE, presentation.content_type)
            .header(CONTENT_DISPOSITION, presentation.content_disposition)
            .body(streaming_body(replay, object, response_range, permit))
            .map_err(|_| HttpError::Storage)
    }
}

/// Start at byte zero so the first media read supplies both validators and
/// identification bytes. For a seek, limit this read to just the prefix.
async fn read_start(
    storage: &Client,
    delivery: &AuthorizedDelivery<'_>,
    requested: Option<ByteRange>,
    storage_reads: &mut u8,
) -> Result<ObjectRead, HttpError> {
    let prefix_end = PREFIX_BYTES as u64 - 1;
    let range = match requested {
        None | Some(ByteRange::From(0)) => None,
        Some(ByteRange::Closed { first: 0, last }) => Some(ByteRange::Closed {
            first: 0,
            last: last.max(prefix_end),
        }),
        Some(_) => Some(ByteRange::Closed {
            first: 0,
            last: prefix_end,
        }),
    };

    *storage_reads += 1;
    match storage.read(delivery, range, None).await {
        // Only an empty object can reject a range beginning at zero. A 416
        // need not provide validators, so obtain them before evaluating conditions.
        Err(gcs::Error::Unsatisfiable { .. }) => {
            *storage_reads += 1;
            let empty = storage.read(delivery, None, None).await?;
            if empty.size != 0 {
                return Err(HttpError::Storage);
            }

            Ok(empty)
        }
        result => result.map_err(HttpError::from),
    }
}

fn not_modified(headers: &HeaderMap, tag: &str, modified: SystemTime) -> bool {
    if headers.contains_key(IF_NONE_MATCH) {
        return headers.get_all(IF_NONE_MATCH).iter().any(|field| {
            let Ok(value) = field.to_str() else {
                return false;
            };

            value.trim() == "*"
                || value.split(',').any(|candidate| {
                    let candidate = candidate.trim();
                    candidate.strip_prefix("W/").unwrap_or(candidate) == tag
                })
        });
    }

    let mut dates = headers.get_all(IF_MODIFIED_SINCE).iter();
    let date = dates
        .next()
        .and_then(|field| httpdate::parse_http_date(field.to_str().ok()?).ok());

    dates.next().is_none() && date.is_some_and(|date| modified <= date)
}

fn if_range_matches(headers: &HeaderMap, tag: &str, modified: SystemTime) -> bool {
    let mut fields = headers.get_all(IF_RANGE).iter();
    let Some(field) = fields.next() else {
        return true;
    };
    let Ok(value) = field.to_str() else {
        return false;
    };

    // If-Range requires a strong tag or an exact date, not a weak comparison
    // or the earlier-than-or-equal test used for If-Modified-Since.
    fields.next().is_none()
        && (value == tag || httpdate::parse_http_date(value).ok() == Some(modified))
}

/// Only explicit inline requests need content identification before a 304 or 416.
async fn check_inline_eligibility(
    request: &DeliveryRequest<'_>,
    object: &mut ObjectRead,
) -> Result<(), HttpError> {
    if request.disposition == Some(Disposition::Inline) {
        let (prefix, _) = read_prefix(object).await?;
        presentation::raw(request, &prefix).ok_or(HttpError::Unacceptable)?;
    }

    Ok(())
}

/// Retain the prefix and any unused tail of the last chunk for replay. Only
/// fragmented prefixes need a copy; a contiguous prefix shares its allocation.
async fn read_prefix(object: &mut ObjectRead) -> Result<(Bytes, Bytes), HttpError> {
    let needed = object.size.min(PREFIX_BYTES as u64) as usize;
    if needed == 0 {
        return Ok((Bytes::new(), Bytes::new()));
    }

    let mut chunk = object.chunk().await?.ok_or(HttpError::Storage)?;
    if chunk.len() >= needed {
        return Ok((chunk.split_to(needed), chunk));
    }

    let mut prefix = Vec::with_capacity(needed);
    prefix.extend_from_slice(&chunk);
    while prefix.len() < needed {
        chunk = object.chunk().await?.ok_or(HttpError::Storage)?;
        let count = chunk.len().min(needed - prefix.len());
        prefix.extend_from_slice(&chunk.split_to(count));
    }

    Ok((Bytes::from(prefix), chunk))
}

/// A seek or an If-Range fallback can require a second read of the same generation.
async fn read_pinned(
    storage: &Client,
    delivery: &AuthorizedDelivery<'_>,
    range: Option<ByteRange>,
    first: ObjectRead,
    storage_reads: &mut u8,
) -> Result<ObjectRead, HttpError> {
    let generation = first.generation;
    let size = first.size;
    let modified = first.last_modified;
    drop(first);

    // The storage client already checks the requested generation and range.
    *storage_reads += 1;
    let object = storage.read(delivery, range, Some(generation)).await?;
    if object.size != size || object.last_modified != modified {
        return Err(HttpError::Storage);
    }

    Ok(object)
}

fn streaming_body(
    replay: Option<(Bytes, Bytes)>,
    mut object: ObjectRead,
    response_range: Range<u64>,
    permit: OwnedSemaphorePermit,
) -> Body {
    let frames = try_stream! {
        // Hold the concurrency slot for the lifetime of the download.
        let _permit = permit;

        if let Some((prefix, remainder)) = replay && !prefix.is_empty() {
            if response_range.end <= prefix.len() as u64 {
                let offsets = response_range.start as usize..response_range.end as usize;
                yield Frame::data(prefix.slice(offsets));

                return;
            }

            yield Frame::data(prefix);

            if !remainder.is_empty() {
                yield Frame::data(remainder);
            }
        }

        while let Some(chunk) = object.chunk().await? {
            yield Frame::data(chunk);
        }
    };

    StreamBody::new(frames).boxed_unsync()
}

fn etag(delivery: &AuthorizedDelivery<'_>, generation: NonZeroU64) -> String {
    let (bucket, object) = delivery.object();
    // Bucket names can't contain NUL, and the generation is always eight bytes.
    let hash = Sha256::new()
        .chain_update(bucket)
        .chain_update([0])
        .chain_update(object)
        .chain_update(generation.get().to_be_bytes())
        .finalize();

    format!(r#""{}""#, URL_SAFE_NO_PAD.encode(hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validators_follow_object_identity_and_generation_not_presentation() {
        let tag = |bucket, path, version| {
            let delivery = AuthorizedDelivery::for_test(bucket, path);
            etag(&delivery, NonZeroU64::new(version).unwrap())
        };
        let first = tag("private-media", "/photos/YQ/raw", 42);

        assert_eq!(
            first,
            tag("private-media", "/photos/YQ/raw/disposition:attachment", 42)
        );
        assert_ne!(first, tag("private-media", "/photos/YQ/raw", 43));
        assert_ne!(first, tag("private-media", "/photos/Yg/raw", 42));
        assert_ne!(first, tag("other-media", "/photos/YQ/raw", 42));
    }
}
