//! Image Transformation admission, delivery and processing limits.

use crate::delivery::{ImageFormat, ImageTransformation, MAX_OUTPUT_DIMENSION};
use crate::server::{AuthorizedDelivery, DeliveryResult, HttpError, WriteDeadline, full_body};
use crate::{gcs, presentation, vips};
use hyper::Response;
use hyper::body::Bytes;
use hyper::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

const TRANSFORMATION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
const PROCESSING_LIMITS: vips::Limits = vips::Limits {
    max_input_dimension: 16_384,
    max_input_pixels: 50_000_000,
    max_output_dimension: MAX_OUTPUT_DIMENSION,
    max_output_bytes: 10 * 1024 * 1024,
};

pub(crate) struct Handler {
    active: Arc<Semaphore>,
    waiting: Semaphore,
    max_queue_wait: Duration,
}

// Bytes::from_owner keeps the slot until HTTP/2 drops the last slice of the output.
struct EncodedImage {
    webp: vips::Webp,
    _permit: OwnedSemaphorePermit,
}

impl Handler {
    pub(crate) fn new(max_active: usize, max_waiting: usize, max_queue_wait: Duration) -> Self {
        Self {
            active: Arc::new(Semaphore::new(max_active)),
            waiting: Semaphore::new(max_waiting),
            max_queue_wait,
        }
    }

    pub(crate) async fn serve(
        &self,
        delivery: AuthorizedDelivery<'_>,
        storage: &gcs::Client,
    ) -> DeliveryResult {
        let request = delivery.request();
        let Some(ImageTransformation {
            format: ImageFormat::Webp,
            width,
            height,
        }) = request.transformation
        else {
            return Err(HttpError::Unacceptable);
        };

        let permit = self.admit().await.ok_or(HttpError::Overloaded)?;
        let deadline = Instant::now() + TRANSFORMATION_TIMEOUT;

        let input = timeout_at(deadline, storage.download(&delivery, MAX_INPUT_BYTES))
            .await
            .map_err(|_| HttpError::Timeout)??;
        if input.is_empty() {
            return Err(HttpError::Unacceptable);
        }

        let image = encode(permit, deadline, move || {
            transform_jpeg(&input, width, height)
        })
        .await?;
        let presentation = presentation::webp(request);
        let response = Response::builder()
            .extension(WriteDeadline(deadline))
            .header(CONTENT_LENGTH, image.webp.bytes.len())
            .header(CONTENT_TYPE, presentation.content_type)
            .header(CONTENT_DISPOSITION, presentation.content_disposition)
            .header("x-result-width", image.webp.width)
            .header("x-result-height", image.webp.height)
            .body(full_body(Bytes::from_owner(image)))
            .map_err(|_| HttpError::Internal)?;

        if Instant::now() >= deadline {
            return Err(HttpError::Timeout);
        }

        Ok(response)
    }

    async fn admit(&self) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = Arc::clone(&self.active).try_acquire_owned() {
            return Some(permit);
        }

        // The queue slot is released on admission, timeout or cancellation.
        let _queue_slot = self.waiting.try_acquire().ok()?;

        // At the deadline, reject even if a slot just became available.
        tokio::select! {
            biased;
            _ = sleep(self.max_queue_wait) => None,
            permit = Arc::clone(&self.active).acquire_owned() => permit.ok(),
        }
    }
}

impl AsRef<[u8]> for EncodedImage {
    fn as_ref(&self) -> &[u8] {
        &self.webp.bytes
    }
}

async fn encode(
    permit: OwnedSemaphorePermit,
    deadline: Instant,
    transform: impl FnOnce() -> Result<vips::Webp, vips::Error> + Send + 'static,
) -> Result<EncodedImage, HttpError> {
    // Dropping the join handle cannot stop running native work. The worker
    // must own the permit and pass it on with the encoded bytes on success.
    let worker = spawn_blocking(move || {
        // The shared blocking pool may have queued this job past its deadline.
        if Instant::now() >= deadline {
            return Err(HttpError::Timeout);
        }

        let webp = transform().map_err(|error| match error {
            vips::Error::Initialization => HttpError::Internal,
            // Lazy JPEG decoding can also fail while writing the WebP.
            vips::Error::InvalidImage | vips::Error::LimitExceeded | vips::Error::Processing => {
                HttpError::Unacceptable
            }
        })?;

        Ok(EncodedImage {
            webp,
            _permit: permit,
        })
    });

    tokio::select! {
        biased;
        _ = sleep_until(deadline) => Err(HttpError::Timeout),
        result = worker => result.map_err(|_| HttpError::Internal)?,
    }
}

fn transform_jpeg(
    input: &[u8],
    width: Option<u32>,
    height: Option<u32>,
) -> Result<vips::Webp, vips::Error> {
    // Only explicit bounds request resizing. Leave omitted axes unconstrained
    // for any eligible input, then enforce the output limit before encoding.
    let width = width.unwrap_or(PROCESSING_LIMITS.max_input_dimension);
    let height = height.unwrap_or(PROCESSING_LIMITS.max_input_dimension);

    vips::jpeg_to_webp(input, width, height, PROCESSING_LIMITS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Waker};
    use tokio::sync::oneshot;
    use tokio::time::{advance, timeout};

    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");

    impl Handler {
        pub(crate) async fn hold_slot_for_test(&self) -> OwnedSemaphorePermit {
            self.admit().await.expect("expected an active slot")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_active_and_waiting_transformations_separately() {
        let handler = Handler::new(
            crate::MAX_ACTIVE_TRANSFORMATIONS,
            crate::MAX_WAITING_TRANSFORMATIONS,
            crate::MAX_TRANSFORMATION_QUEUE_WAIT,
        );
        let first = handler.admit().await.unwrap();
        let _second = handler.admit().await.unwrap();

        // Poll each request once to fill the queue without advancing the clock.
        let mut context = Context::from_waker(Waker::noop());
        let mut waiting = Vec::new();
        for _ in 0..64 {
            let mut request = Box::pin(handler.admit());
            assert!(request.as_mut().poll(&mut context).is_pending());
            waiting.push(request);
        }

        let start = Instant::now();
        assert!(handler.admit().await.is_none());
        assert_eq!(start.elapsed(), Duration::ZERO);

        drop(first);
        let _next = waiting.remove(0).await.unwrap();
        let mut replacement = std::pin::pin!(handler.admit());
        assert!(replacement.as_mut().poll(&mut context).is_pending());
        assert!(handler.admit().await.is_none());
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn an_expired_job_does_not_start_native_work() {
        let handler = Handler::new(1, 0, Duration::ZERO);
        let permit = handler.admit().await.unwrap();
        let (started, running) = oneshot::channel();

        let result = encode(permit, Instant::now(), move || {
            started.send(()).unwrap();
            transform_jpeg(JPEG, None, None)
        })
        .await;

        assert!(matches!(result, Err(HttpError::Timeout)));
        assert!(running.await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_worker_keeps_its_slot_until_native_work_stops() {
        let handler = Handler::new(1, 0, Duration::ZERO);
        let permit = handler.admit().await.unwrap();
        let deadline = Instant::now() + TRANSFORMATION_TIMEOUT;
        let (started, running) = oneshot::channel();
        let (finish, resume) = oneshot::channel();
        let mut encoding = std::pin::pin!(encode(permit, deadline, move || {
            started.send(()).unwrap();
            resume.blocking_recv().unwrap();
            transform_jpeg(JPEG, None, None)
        }));

        tokio::select! {
            _ = &mut encoding => panic!("expected a running worker"),
            result = running => result.unwrap(),
        }
        advance(TRANSFORMATION_TIMEOUT).await;
        assert!(matches!(encoding.await, Err(HttpError::Timeout)));
        assert!(handler.admit().await.is_none());

        finish.send(()).unwrap();
        tokio::time::resume();
        let _next = timeout(Duration::from_secs(3), handler.active.acquire())
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn fits_the_oriented_jpeg_to_only_the_requested_bounds() {
        for (width, height, expected) in [
            (None, None, (48, 96)),
            (Some(12), None, (12, 24)),
            (None, Some(32), (16, 32)),
            (Some(32), Some(24), (12, 24)),
            (Some(8192), Some(8192), (48, 96)),
        ] {
            let image = transform_jpeg(JPEG, width, height).unwrap();

            assert_eq!((image.width, image.height), expected);
            assert_eq!(&image.bytes[8..12], b"WEBP");
        }
    }

    #[test]
    fn rejects_oversized_results_without_implicitly_resizing() {
        // 12,288 × 12. A height of 9 would still leave the result 9,216 pixels wide.
        let wide = include_bytes!("../test/fixtures/wide.jpg");

        for height in [None, Some(9)] {
            assert_eq!(
                transform_jpeg(wide, None, height).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }

        let image = transform_jpeg(wide, Some(8192), None).unwrap();

        assert_eq!((image.width, image.height), (8192, 8));
    }

    #[test]
    fn checks_input_dimensions_and_pixel_count_before_resizing() {
        let sof = JPEG.windows(2).position(|p| p == [0xff, 0xc0]).unwrap();

        for (width, height) in [(16385_u16, 48_u16), (8000, 7000)] {
            let mut jpeg = JPEG.to_vec();
            jpeg[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
            jpeg[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());

            assert_eq!(
                transform_jpeg(&jpeg, Some(12), Some(24)).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }
    }
}
