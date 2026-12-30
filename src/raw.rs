//! Raw delivery and per-instance admission.

use crate::gcs;
use crate::server::{AuthorizedDelivery, NOT_IMPLEMENTED};
use hyper::StatusCode;
use std::sync::Arc;
use tokio::sync::Semaphore;

pub(crate) struct Handler {
    permits: Arc<Semaphore>,
}

impl Handler {
    pub(crate) fn new(max_streams: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(max_streams)),
        }
    }

    pub(crate) fn serve(
        &self,
        delivery: AuthorizedDelivery<'_>,
        _storage: &gcs::Client,
    ) -> (StatusCode, &'static str) {
        debug_assert!(delivery.is_raw());

        let Ok(_permit) = Arc::clone(&self.permits).try_acquire_owned() else {
            return (StatusCode::SERVICE_UNAVAILABLE, r#"{"error":"overloaded"}"#);
        };

        // Errors release the slot here. A streaming response must own the permit.
        NOT_IMPLEMENTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::OwnedSemaphorePermit;

    impl Handler {
        pub(crate) fn occupy_slot(&self) -> OwnedSemaphorePermit {
            Arc::clone(&self.permits).try_acquire_owned().unwrap()
        }
    }

    #[test]
    fn rejects_excess_requests_until_a_slot_is_released() {
        let handler = Handler::new(2);
        let storage = gcs::Client::for_test("http://127.0.0.1:0");
        let serve = || {
            let delivery = AuthorizedDelivery::for_test("private-media", "/photos/YQ/raw");
            handler.serve(delivery, &storage)
        };

        let _first = handler.occupy_slot();
        let second = handler.occupy_slot();
        assert_eq!(serve().0, StatusCode::SERVICE_UNAVAILABLE);

        drop(second);
        assert_eq!(serve(), NOT_IMPLEMENTED);
        assert_eq!(serve(), NOT_IMPLEMENTED);
    }
}
