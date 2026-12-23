//! Tells work that is slow from work that is stuck.

use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::time::timeout;

/// Counts the steps of the thread that uses the disk.
#[derive(Clone, Default)]
pub struct Progress(Arc<AtomicU64>);

impl Progress {
    pub fn step(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub fn steps(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// Waits for `work` as long as there are steps. Returns nothing once `limit` has
    /// passed without one.
    pub async fn watch<T>(&self, work: impl Future<Output = T>, limit: Duration) -> Option<T> {
        let mut work = pin!(work);
        loop {
            let before = self.steps();
            if let Ok(done) = timeout(limit, &mut work).await {
                return Some(done);
            }
            if self.steps() == before {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slow_work_may_take_longer_than_the_limit() {
        let progress = Progress::default();
        let limit = Duration::from_millis(500);
        let work = async {
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                progress.step();
            }
        };
        assert_eq!(progress.watch(work, limit).await, Some(()));
    }

    #[tokio::test]
    async fn work_without_a_step_is_given_up_on() {
        let progress = Progress::default();
        // Earlier steps do not help.
        progress.step();
        let work = std::future::pending::<()>();
        let watched = progress.watch(work, Duration::from_millis(50));
        let result = timeout(Duration::from_secs(10), watched).await;
        assert_eq!(result.unwrap(), None);
    }
}
