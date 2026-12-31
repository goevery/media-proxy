//! Image Transformation admission, delivery and processing limits.

use crate::logging::ImageMeasurements;
use crate::server::{AuthorizedDelivery, DeliveryResult, HttpError, WriteDeadline, full_body};
use crate::transformation::MAX_OUTPUT_DIMENSION;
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
struct InFlightImage {
    output: vips::EncodedImage,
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
        measurements: &mut ImageMeasurements,
    ) -> DeliveryResult {
        let request = delivery.request();
        let Some(transformation) = request.transformation else {
            return Err(HttpError::Unacceptable);
        };

        let permit = measurements.queue.wait(self.admit()).await?;
        let deadline = Instant::now() + TRANSFORMATION_TIMEOUT;

        let download = timeout_at(deadline, storage.download(&delivery, MAX_INPUT_BYTES));
        let input = measurements
            .download
            .measure(download)
            .await
            .map_err(|_| HttpError::TransformationDeadline)??;
        measurements.input_bytes = Some(input.len());
        if input.is_empty() {
            return Err(HttpError::InvalidImage);
        }

        let processing = encode(permit, deadline, move || {
            vips::transform(&input, transformation, PROCESSING_LIMITS)
        });
        let image = measurements.processing.measure(processing).await?;
        measurements.encoded(
            image.output.input_format,
            image.output.width,
            image.output.height,
        );

        let presentation = presentation::image(request, transformation.format);
        let response = Response::builder()
            .extension(WriteDeadline(deadline))
            .header(CONTENT_LENGTH, image.output.bytes.len())
            .header(CONTENT_TYPE, presentation.content_type)
            .header(CONTENT_DISPOSITION, presentation.content_disposition)
            .header("x-result-width", image.output.width)
            .header("x-result-height", image.output.height)
            .body(full_body(Bytes::from_owner(image)))
            .map_err(|_| HttpError::Internal)?;

        if Instant::now() >= deadline {
            return Err(HttpError::TransformationDeadline);
        }

        Ok(response)
    }

    async fn admit(&self) -> Result<OwnedSemaphorePermit, HttpError> {
        if let Ok(permit) = Arc::clone(&self.active).try_acquire_owned() {
            return Ok(permit);
        }

        // The queue slot is released on admission, timeout or cancellation.
        let _queue_slot = self
            .waiting
            .try_acquire()
            .map_err(|_| HttpError::QueueFull)?;

        // At the deadline, reject even if a slot just became available.
        tokio::select! {
            biased;
            _ = sleep(self.max_queue_wait) => Err(HttpError::QueueTimeout),
            permit = Arc::clone(&self.active).acquire_owned() => permit.map_err(|_| HttpError::Internal),
        }
    }
}

impl AsRef<[u8]> for InFlightImage {
    fn as_ref(&self) -> &[u8] {
        &self.output.bytes
    }
}

async fn encode(
    permit: OwnedSemaphorePermit,
    deadline: Instant,
    transform: impl FnOnce() -> Result<vips::EncodedImage, vips::Error> + Send + 'static,
) -> Result<InFlightImage, HttpError> {
    // Dropping the join handle cannot stop running native work. The worker
    // must own the permit and pass it on with the encoded bytes on success.
    let worker = spawn_blocking(move || {
        // The shared blocking pool may have queued this job past its deadline.
        if Instant::now() >= deadline {
            return Err(HttpError::TransformationDeadline);
        }

        let output = transform().map_err(|error| match error {
            vips::Error::Initialization => HttpError::Internal,
            vips::Error::UnsupportedFormat => HttpError::UnsupportedFormat,
            vips::Error::InvalidImage => HttpError::InvalidImage,
            vips::Error::LimitExceeded => HttpError::ImageLimit,
            vips::Error::OutputTooLarge => HttpError::OutputTooLarge,
            // Lazy decoding can also fail while writing the output.
            vips::Error::Processing => HttpError::Processing,
        })?;

        Ok(InFlightImage {
            output,
            _permit: permit,
        })
    });

    tokio::select! {
        biased;
        _ = sleep_until(deadline) => Err(HttpError::TransformationDeadline),
        result = worker => result.map_err(|_| HttpError::Internal)?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transformation::{ImageFormat, ImageTransformation};
    use std::task::{Context, Waker};
    use tokio::sync::oneshot;
    use tokio::time::{advance, timeout};

    const JPEG: &[u8] = include_bytes!("../test/fixtures/oriented.jpg");

    fn transform(
        input: &[u8],
        options: ImageTransformation,
    ) -> Result<vips::EncodedImage, vips::Error> {
        vips::transform(input, options, PROCESSING_LIMITS)
    }

    fn webp(width: Option<u32>, height: Option<u32>) -> ImageTransformation {
        ImageTransformation {
            width,
            height,
            format: ImageFormat::Webp,
        }
    }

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
        assert!(matches!(handler.admit().await, Err(HttpError::QueueFull)));
        assert_eq!(start.elapsed(), Duration::ZERO);

        drop(first);
        let _next = waiting.remove(0).await.unwrap();
        let mut replacement = std::pin::pin!(handler.admit());
        assert!(replacement.as_mut().poll(&mut context).is_pending());
        assert!(matches!(handler.admit().await, Err(HttpError::QueueFull)));
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn an_expired_job_does_not_start_native_work() {
        let handler = Handler::new(1, 0, Duration::ZERO);
        let permit = handler.admit().await.unwrap();
        let (started, running) = oneshot::channel();

        let result = encode(permit, Instant::now(), move || {
            started.send(()).unwrap();
            transform(JPEG, webp(None, None))
        })
        .await;

        assert!(matches!(result, Err(HttpError::TransformationDeadline)));
        assert!(running.await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_worker_keeps_its_slot_until_native_work_stops() {
        let handler = Handler::new(1, 0, Duration::ZERO);
        let permit = handler.admit().await.unwrap();
        let deadline = Instant::now() + TRANSFORMATION_TIMEOUT;
        let (started, running) = oneshot::channel();
        let (finish, resume) = oneshot::channel();
        let processing = encode(permit, deadline, move || {
            started.send(()).unwrap();
            resume.blocking_recv().unwrap();
            transform(JPEG, webp(None, None))
        });
        let mut measurements = ImageMeasurements::new(ImageFormat::Webp);
        let mut encoding = Box::pin(measurements.processing.measure(processing));

        tokio::select! {
            _ = &mut encoding => panic!("expected a running worker"),
            result = running => result.unwrap(),
        }
        advance(TRANSFORMATION_TIMEOUT).await;
        assert!(matches!(
            encoding.await,
            Err(HttpError::TransformationDeadline)
        ));
        assert!(matches!(handler.admit().await, Err(HttpError::QueueFull)));

        // The stream stopped waiting five seconds ago, but the worker is still running.
        advance(Duration::from_secs(5)).await;
        assert_eq!(
            serde_json::to_value(measurements.processing).unwrap(),
            30_000.0
        );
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
            let image = transform(JPEG, webp(width, height)).unwrap();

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
                transform(wide, webp(None, height)).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }

        let image = transform(wide, webp(Some(8192), None)).unwrap();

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
                transform(&jpeg, webp(Some(12), Some(24))).unwrap_err(),
                vips::Error::LimitExceeded
            );
        }
    }
}
