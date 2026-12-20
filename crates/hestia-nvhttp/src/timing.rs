//! Request timings. Only static labels and numeric measurements reach the log.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

pub const LOG_TARGET: &str = "hestia_timing";
static STARTED: OnceLock<Instant> = OnceLock::new();
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

pub(crate) struct Timing {
    request: Option<u64>,
    operation: &'static str,
    transport: &'static str,
}

impl Timing {
    pub(crate) fn new(target: &str, transport: &'static str) -> Self {
        Self {
            request: log::log_enabled!(target: LOG_TARGET, log::Level::Debug).then(|| {
                STARTED.get_or_init(Instant::now);
                NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
            }),
            operation: operation(target),
            transport,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.request.is_some()
    }

    pub(crate) fn measure<T, E>(&self, phase: &'static str, work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let Some(request) = self.request else { return work() };
        let start = Instant::now();
        let result = work();
        log::debug!(
            target: LOG_TARGET,
            "request={request} op={} transport={} phase={phase} elapsed_ms={:.3} finished_ms={:.3} ok={}",
            self.operation,
            self.transport,
            start.elapsed().as_secs_f64() * 1000.0,
            STARTED.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0,
            result.is_ok(),
        );
        result
    }
}

fn operation(target: &str) -> &'static str {
    match target.split('?').next().unwrap_or_default() {
        "/serverinfo" => "server_info",
        "/applist" => "app_list",
        "/appasset" => "artwork",
        "/launch" => "launch",
        "/resume" => "resume",
        "/api/hestia/v1/capabilities" => "capabilities",
        "/api/hestia/v1/session/prepare" => "prepare",
        "/api/hestia/v1/session/stop" => "stop",
        "/api/hestia/v1/diagnostics" => "diagnostics",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::operation;

    #[test]
    fn request_labels_omit_query_data_and_arbitrary_paths() {
        assert_eq!(operation("/serverinfo?uniqueid=secret"), "server_info");
        assert_eq!(operation("/private-path?token=secret"), "other");
    }
}
