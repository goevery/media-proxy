//! Measure only the work awaited by the stream, including its last, cancelled wait.

use serde::{Serialize, Serializer};
use std::{future::poll_fn, pin::pin, time::Duration};
use tokio::time::Instant;

#[derive(Default)]
pub(crate) struct Timing(Option<Duration>);

struct Timer<'a> {
    elapsed: &'a mut Duration,
    started: Option<Instant>,
}

impl Timing {
    /// Include the first poll, for example scheduling a blocking worker.
    pub(crate) async fn measure<F: Future>(&mut self, future: F) -> F::Output {
        let _timer = Timer {
            elapsed: self.0.get_or_insert_default(),
            started: Some(Instant::now()),
        };

        future.await
    }

    /// Accumulate only waits that actually block. An immediately ready frame
    /// or capacity grant needs no clock reads.
    pub(crate) async fn wait<F: Future>(&mut self, future: F) -> F::Output {
        let mut future = pin!(future);
        let mut timer = Timer {
            elapsed: self.0.get_or_insert_default(),
            started: None,
        };

        poll_fn(|cx| {
            let result = future.as_mut().poll(cx);
            if result.is_pending() {
                timer.started.get_or_insert_with(Instant::now);
            }

            result
        })
        .await
    }

    pub(super) fn unstarted(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.0.unwrap_or_default()
    }
}

impl Serialize for Timing {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.map(milliseconds).serialize(serializer)
    }
}

pub(super) fn milliseconds(elapsed: Duration) -> f64 {
    elapsed.as_micros() as f64 / 1_000.0
}

impl Drop for Timer<'_> {
    fn drop(&mut self) {
        if let Some(started) = self.started {
            *self.elapsed += started.elapsed();
        }
    }
}
