//! Best-effort structured logging. Only typed events cross the queue, never
//! requests, credentials or error objects containing upstream diagnostics.

mod request;
mod timing;

pub(crate) use request::{ImageMeasurements, RequestLog};
use serde::Serialize;
use std::{
    io::{self, Write},
    net::SocketAddr,
    num::NonZeroU64,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

const QUEUE_CAPACITY: usize = 1024;

#[derive(Clone)]
pub(crate) struct Logger {
    events: SyncSender<Event>,
    dropped: Arc<AtomicU64>,
}

struct Writer {
    events: Receiver<Event>,
    dropped: Arc<AtomicU64>,
}

#[derive(Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum Severity {
    Info,
    Notice,
    Warning,
    Error,
    Critical,
}

#[derive(Serialize)]
#[serde(tag = "message")]
enum Event {
    #[serde(rename = "h2c origin listening")]
    Listening { listen_addr: SocketAddr },
    #[serde(rename = "HTTP connection failed")]
    ConnectionFailed,
    #[serde(rename = "Origin request finished")]
    Request(request::Summary),
    #[serde(rename = "Media proxy stopped")]
    Fatal { reason: &'static str },
}

#[derive(Serialize)]
struct Entry {
    severity: Severity,
    #[serde(flatten)]
    event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped_logs: Option<NonZeroU64>,
}

pub(crate) fn start() -> Result<Logger, &'static str> {
    let (logger, writer) = channel(QUEUE_CAPACITY);
    thread::Builder::new()
        .name("log-writer".into())
        .spawn(move || writer.run(io::stdout()))
        .map_err(|_| "failed to start log writer")?;

    Ok(logger)
}

/// Called from synchronous main on exit, even if the writer never started.
pub(crate) fn fatal(reason: &'static str) {
    let _ = Event::Fatal { reason }.write(&mut io::stdout(), &mut Vec::new(), 0);
}

impl Logger {
    pub(crate) fn listening(&self, listen_addr: SocketAddr) {
        self.submit(Event::Listening { listen_addr });
    }

    pub(crate) fn connection_failed(&self) {
        self.submit(Event::ConnectionFailed);
    }

    fn submit(&self, event: Event) {
        if self.events.try_send(event).is_err() {
            self.dropped.fetch_add(1, Relaxed);
        }
    }
}

fn channel(capacity: usize) -> (Logger, Writer) {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    let logger = Logger {
        events: sender,
        dropped: Arc::clone(&dropped),
    };
    let writer = Writer {
        events: receiver,
        dropped,
    };

    (logger, writer)
}

impl Writer {
    fn run(self, mut output: impl Write) {
        let mut line = Vec::new();

        for event in self.events {
            // Report losses on the next successful write, without adding more
            // traffic to a saturated queue or recursing on a broken stdout.
            let dropped = self.dropped.swap(0, Relaxed);
            if event.write(&mut output, &mut line, dropped).is_err() {
                self.dropped.fetch_add(dropped + 1, Relaxed);
            }
        }
    }
}

impl Event {
    fn write(self, output: &mut impl Write, line: &mut Vec<u8>, dropped: u64) -> io::Result<()> {
        let severity = match self {
            Self::Listening { .. } => Severity::Notice,
            Self::ConnectionFailed => Severity::Warning,
            Self::Request(ref summary) => summary.severity(),
            Self::Fatal { .. } => Severity::Critical,
        };
        let entry = Entry {
            severity,
            event: self,
            dropped_logs: NonZeroU64::new(dropped),
        };

        line.clear();
        serde_json::to_writer(&mut *line, &entry)?;
        line.push(b'\n');

        output.write_all(line)
    }
}

#[cfg(test)]
pub(crate) struct CapturedLogs(Receiver<Event>);

#[cfg(test)]
impl CapturedLogs {
    pub(crate) fn channel() -> (Logger, Self) {
        let (log, writer) = channel(64);

        (log, Self(writer.events))
    }

    pub(crate) fn take(&self) -> serde_json::Value {
        let event = self.0.try_recv().expect("expected a log entry");
        let mut output = Vec::new();
        event.write(&mut output, &mut Vec::new(), 0).unwrap();

        serde_json::from_slice(&output).unwrap()
    }

    pub(crate) fn assert_empty(&self) {
        assert!(self.0.try_recv().is_err(), "unexpected log entry");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;

    fn entries(output: &[u8]) -> Vec<Value> {
        assert!(output.ends_with(b"\n"));

        std::str::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn lifecycle_events_only_include_allowlisted_fields() {
        let (log, writer) = channel(2);
        log.listening("[::1]:8080".parse().unwrap());
        log.connection_failed();
        drop(log);

        let mut output = Vec::new();
        writer.run(&mut output);

        let reason = "failed to bind LISTEN_ADDR";
        Event::Fatal { reason }
            .write(&mut output, &mut Vec::new(), 0)
            .unwrap();

        assert_eq!(
            entries(&output),
            [
                json!({
                    "severity": "NOTICE",
                    "message": "h2c origin listening",
                    "listen_addr": "[::1]:8080",
                }),
                json!({"severity": "WARNING", "message": "HTTP connection failed"}),
                json!({"severity": "CRITICAL", "message": "Media proxy stopped", "reason": reason}),
            ]
        );
    }

    #[test]
    fn producers_never_wait_for_the_writer_and_losses_are_reported_once() {
        let (log, writer) = channel(2);
        log.connection_failed();
        log.connection_failed();

        // Keep the receiver idle until both producers finish with a full queue.
        let (finished, completion) = mpsc::channel();
        for producer in [log.clone(), log] {
            let finished = finished.clone();
            thread::spawn(move || {
                for _ in 0..100 {
                    producer.connection_failed();
                }

                finished.send(()).unwrap();
            });
        }

        for _ in 0..2 {
            completion.recv_timeout(Duration::from_secs(3)).unwrap();
        }

        let mut output = Vec::new();
        writer.run(&mut output);
        let records = entries(&output);

        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["dropped_logs"], 200);
        assert!(records[1].get("dropped_logs").is_none());
    }

    #[test]
    fn failed_output_preserves_the_drop_count_without_logging_the_error() {
        struct FailOnce(Option<Vec<u8>>);

        impl Write for FailOnce {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if let Some(output) = &mut self.0 {
                    return output.write(bytes);
                }

                self.0 = Some(Vec::new());

                Err(io::Error::other("private diagnostic"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (log, writer) = channel(2);
        for _ in 0..3 {
            log.connection_failed();
        }

        drop(log);

        let mut output = FailOnce(None);
        writer.run(&mut output);

        assert_eq!(
            entries(&output.0.unwrap()),
            [json!({
                "severity": "WARNING",
                "message": "HTTP connection failed",
                "dropped_logs": 2,
            })]
        );
    }
}
