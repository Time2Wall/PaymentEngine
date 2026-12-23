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

    /// Waits for `work` as long as there are steps. Returns nothing once `limit` has
    /// passed without one.
    pub async fn watch<T>(&self, work: impl Future<Output = T>, limit: Duration) -> Option<T> {
        let mut work = pin!(work);
        loop {
            let before = self.0.load(Ordering::Relaxed);
            if let Ok(done) = timeout(limit, &mut work).await {
                return Some(done);
            }
            if self.0.load(Ordering::Relaxed) == before {
                return None;
            }
        }
    }
}
