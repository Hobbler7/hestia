//! Bounded background work for the app grid's artwork.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[derive(Default)]
pub(super) struct Workers {
    // The controller shares these lanes across app grids. Requests already
    // underway can finish, while a closed grid stops claiming new work.
    lanes: [Mutex<()>; 4],
}

impl Workers {
    pub(super) fn for_each(&self, count: usize, is_current: impl Fn() -> bool + Sync, fetch: impl Fn(usize) + Sync) {
        let next = AtomicUsize::new(0);
        let (next, is_current, fetch) = (&next, &is_current, &fetch);
        thread::scope(|scope| {
            for lane in self.lanes.iter().take(count) {
                let work = move || {
                    let _lane = lane.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    while is_current() {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            break;
                        }
                        fetch(index);
                    }
                };
                if let Err(error) = thread::Builder::new()
                    .name("hestia-artwork".into())
                    .spawn_scoped(scope, work)
                {
                    log::warn!("failed to spawn artwork worker: {error}");
                    work();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn leaving_the_grid_stops_new_requests() {
        let workers = Workers::default();
        let current = AtomicBool::new(true);
        let started = AtomicUsize::new(0);

        workers.for_each(
            12,
            || current.load(Ordering::Acquire),
            |_| {
                started.fetch_add(1, Ordering::Relaxed);
                current.store(false, Ordering::Release);
            },
        );
        assert!((1..=4).contains(&started.load(Ordering::Relaxed)));
    }

    #[test]
    fn four_requests_can_run_at_once_and_each_item_runs_once() {
        let workers = Workers::default();
        let seen = Mutex::new(Vec::new());
        let ready = Condvar::new();
        workers.for_each(
            12,
            || true,
            |index| {
                let mut seen = seen.lock().unwrap();
                seen.push(index);
                ready.notify_all();
                let (seen, _) = ready
                    .wait_timeout_while(seen, Duration::from_secs(2), |seen| seen.len() < 4)
                    .unwrap();
                assert!(seen.len() >= 4, "four artwork jobs must be able to run together");
            },
        );
        let mut seen = seen.into_inner().unwrap();
        seen.sort_unstable();
        assert_eq!(seen, (0..12).collect::<Vec<_>>());
    }
}
