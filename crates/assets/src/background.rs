//! Running loads off the main thread.
//!
//! The job pool's dispatch is blocking: the thread that calls
//! `parallel_for` takes part and waits for the batch. So that the main
//! thread never does that, one coordinating thread is started through the
//! platform seam; it owns a [`JobPool`] and spends its life inside a
//! single dispatch whose every lane takes work from the shared queue
//! until the server shuts down. Every loader, and every look at a watched
//! file's modification time, therefore runs on a job-pool lane, and the
//! main thread only ever queues work and collects results.
//!
//! This file is the whole of the arrangement. A job system with detached
//! tasks would replace it with one call per load.

use core::num::NonZeroUsize;
use std::sync::Arc;

use renew_jobs::{JobPool, PoolConfig};
use renew_platform::thread::{ThreadHandle, spawn_named};

use crate::error::AssetError;
use crate::shared::{Shared, Work};
use crate::source::lock;

/// The most load lanes a server starts, whatever its configuration asks
/// for: more than this helps no disk and no decoder.
pub(crate) const MAX_LANES: usize = 64;

/// The running background loader. Dropping it stops the lanes after the
/// loads they are in the middle of, and joins every thread.
pub(crate) struct Background {
    shared: Arc<Shared>,
    coordinator: Option<ThreadHandle<()>>,
}

/// A failure to start the workers, as the error the server reports.
fn workers_failed(error: impl core::fmt::Display) -> AssetError {
    AssetError::Workers {
        detail: error.to_string(),
    }
}

/// Say so when the coordinating thread ended in failure.
fn report_join<E: core::fmt::Display>(joined: Result<(), E>) {
    if let Err(error) = joined {
        renew_diag::error!(target: "renew-assets", "the load coordinator failed: {error}");
    }
}

impl Background {
    /// Start `threads` load lanes: at least one, at most [`MAX_LANES`].
    pub(crate) fn start(shared: &Arc<Shared>, threads: usize) -> Result<Self, AssetError> {
        // The coordinating thread is itself a lane, so the pool supplies
        // the others.
        let threads = threads.clamp(1, MAX_LANES);
        let config = PoolConfig::new(threads - 1).thread_name_prefix("renew-assets");
        let mut pool = JobPool::new(&config).map_err(workers_failed)?;
        let lanes = pool.worker_count() + 1;
        let lane_shared = Arc::clone(shared);
        let coordinator = spawn_named("renew-assets-io", move || {
            pool.parallel_for(0..lanes, NonZeroUsize::MIN, |_| {
                while let Some(work) = lane_shared.wait_for_work() {
                    match work {
                        Work::Load(task) => lane_shared.run(&task),
                        Work::Poll(batch) => lane_shared.run_poll(batch),
                    }
                }
            });
        })
        .map_err(workers_failed)?;
        Ok(Self {
            shared: Arc::clone(shared),
            coordinator: Some(coordinator),
        })
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        {
            // Nothing will be started, and whatever is running is told
            // to stop, so a loader that checks for cancellation ends early.
            let mut registry = lock(&self.shared.registry);
            registry.shutdown = true;
            registry.cancel_flights();
        }
        self.shared.work.notify_all();
        self.coordinator
            .take()
            .into_iter()
            .for_each(|coordinator| report_join(coordinator.join()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_to_start_workers_is_reported_with_its_cause() {
        let error = workers_failed("no more threads");
        assert!(
            matches!(&error, AssetError::Workers { detail } if detail == "no more threads"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            "the asset workers could not be started: no more threads"
        );
    }

    #[test]
    fn a_coordinator_that_failed_or_finished_is_joined_without_a_panic() {
        report_join::<String>(Ok(()));
        report_join(Err("the coordinator panicked".to_string()));
    }
}
