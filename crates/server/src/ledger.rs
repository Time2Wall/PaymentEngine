//! The accounts that all connections share.

use std::{
    collections::{BTreeMap, hash_map},
    io,
    net::IpAddr,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use engine::{Account, ByTx, ClientId, Engine, Rejection, Transaction};
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, spawn_blocking},
    time::sleep,
};

use crate::{
    journal::{DatabaseError, Entry, Journal},
    pace::Pace,
    progress::Progress,
};

/// More shards let more threads work at once. A repeated id is noticed within one shard, so
/// another number, or a stricter rule in the engine, could refuse stored rows.
const SHARDS: usize = 16;

/// How often to check that the disk still answers. With nothing to save, a check does
/// not reach the disk.
const PROBE: Duration = Duration::from_secs(1);

/// All accounts, split by client so that threads rarely wait for each other.
///
/// This works because a dispute must name the owner of its deposit, so no
/// transaction ever needs two shards.
pub struct Ledger {
    shards: [Mutex<Shard>; SHARDS],
    journal: mpsc::UnboundedSender<Entry>,
    /// The newest connection before this start. Numbers go on from here, so each one
    /// means one connection in the records.
    pub last_connection: i64,
    /// Moves on while transactions are restored or saved.
    pub progress: Progress,
}

#[derive(Default)]
struct Shard {
    engine: Engine,
    /// Applied withdrawals. A sender that lost its connection cannot know whether
    /// its last row arrived, so sending it again must not pay out twice.
    withdrawals: ByTx<()>,
    clients: BTreeMap<ClientId, Activity>,
}

/// What the server remembers about a client besides its account.
#[derive(Default)]
struct Activity {
    /// The newest connection that sent a row for this client.
    connection: i64,
    pace: Pace,
}

impl Shard {
    fn apply(&mut self, transaction: Transaction) -> Result<(), Rejection> {
        let Transaction::Withdrawal { tx, .. } = transaction else {
            return self.engine.apply(transaction);
        };
        let hash_map::Entry::Vacant(slot) = self.withdrawals.entry(tx) else {
            return Err(Rejection::DuplicateTransaction);
        };
        self.engine.apply(transaction)?;
        slot.insert(());
        Ok(())
    }
}

impl Ledger {
    /// Restores the accounts from the database, and starts the thread that writes
    /// to it. The thread ends when the ledger is dropped, or when writing fails.
    /// `progress` lets others see that both move on.
    pub fn open(
        database: &Path,
        progress: Progress,
    ) -> Result<(Self, JoinHandle<Result<(), DatabaseError>>), DatabaseError> {
        let journal = Journal::open(database)?;
        let last_connection = journal.last_connection()?;
        let (sender, entries) = mpsc::unbounded_channel();
        let ledger = Self {
            shards: Default::default(),
            journal: sender,
            last_connection,
            progress: progress.clone(),
        };
        journal.replay(|transaction| {
            progress.step();
            ledger.shard(transaction).apply(transaction)
        })?;
        Ok((
            ledger,
            spawn_blocking(move || journal.write(entries, &progress)),
        ))
    }

    /// Counts one row of this client, and returns how long it has to wait. A row that
    /// will be refused as `R009` does not count, because it would slow the newer
    /// connection down.
    pub fn pace(&self, connection: i64, transaction: Transaction, per_second: u32) -> Duration {
        let mut shard = self.shard(transaction);
        let client = shard.clients.entry(transaction.client()).or_default();
        if connection < client.connection {
            return Duration::ZERO;
        }
        client.pace.next(per_second)
    }

    /// Applies one transaction, of which `line` is the text, and returns its answer.
    /// It is only safe on disk after [`Ledger::saved`].
    ///
    /// `connection` counts up. A sender that lost its connection repeats its last row
    /// on a new one, so what the old one still holds must not be applied any more.
    pub fn apply(&self, connection: i64, transaction: Transaction, line: &str) -> &'static str {
        let mut shard = self.shard(transaction);
        let client = shard.clients.entry(transaction.client()).or_default();
        let answer = if connection < client.connection {
            "R009"
        } else {
            client.connection = connection;
            shard
                .apply(transaction)
                .map_or_else(Rejection::code, |()| "ok")
        };
        // Sent before the lock is released, so one client's transactions are stored
        // in the order they were applied.
        self.record_answer(connection, Some(line.to_owned()), answer);
        answer
    }

    /// Records the answer to a row. Its text is left out when it is not a transaction.
    pub fn record_answer(&self, connection: i64, row: Option<String>, answer: &'static str) {
        self.send(Entry::Answered {
            at: SystemTime::now(),
            connection,
            row,
            answer,
        });
    }

    /// Records something that happened to the server or to one connection.
    pub fn record(&self, event: String, connection: Option<i64>, address: Option<IpAddr>) {
        self.send(Entry::Happened {
            at: SystemTime::now(),
            event,
            connection,
            address,
        });
    }

    /// If writing has failed, the thread that writes is gone and `saved` reports it.
    fn send(&self, entry: Entry) {
        self.journal.send(entry).ok();
    }

    /// Waits until everything applied so far is on disk. That includes what other
    /// connections applied, because this connection's answers may depend on it.
    pub async fn saved(&self) -> io::Result<()> {
        let (done, saved) = oneshot::channel();
        self.send(Entry::Barrier(done));
        saved.await.map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    /// Completes when nothing is saved for `limit`, although something waits. Otherwise
    /// every connection would wait for the disk without end, and nobody would be told.
    pub async fn stalled(&self, limit: Duration) {
        while let Some(saved) = self.progress.watch(self.saved(), limit).await {
            if saved.is_err() {
                // The writer failed and will say why, but first it closes the database.
                // That uses the disk too.
                return sleep(limit).await;
            }
            sleep(PROBE).await;
        }
    }

    fn shard(&self, transaction: Transaction) -> MutexGuard<'_, Shard> {
        let shard = usize::from(transaction.client().0) % SHARDS;
        #[expect(clippy::indexing_slicing, reason = "a remainder is a valid index")]
        lock(&self.shards[shard])
    }

    /// A copy of all accounts, ordered by client.
    pub fn accounts(&self) -> Vec<(ClientId, Account)> {
        let mut accounts = Vec::new();
        for shard in &self.shards {
            accounts.extend(lock(shard).engine.accounts());
        }
        accounts.sort_unstable_by_key(|(client, _)| *client);
        accounts
    }
}

/// Never finds a poisoned lock in the real program, because a panic ends it at once, see
/// `Cargo.toml`. A thread that carried on could answer from a payment that was applied
/// but not recorded.
fn lock(shard: &Mutex<Shard>) -> MutexGuard<'_, Shard> {
    shard.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ledger whose entries nobody writes.
    fn ledger() -> (Ledger, mpsc::UnboundedReceiver<Entry>) {
        let (journal, entries) = mpsc::unbounded_channel();
        let ledger = Ledger {
            shards: Default::default(),
            journal,
            last_connection: 0,
            progress: Progress::default(),
        };
        (ledger, entries)
    }

    async fn is_noticed(ledger: &Ledger) -> bool {
        let stalled = ledger.stalled(Duration::from_millis(50));
        let noticed = tokio::time::timeout(Duration::from_secs(10), stalled).await;
        noticed.is_ok()
    }

    #[tokio::test]
    async fn a_writer_that_never_answers_is_noticed() {
        // Holding on to the entries is what a writer does while its disk hangs.
        let (ledger, _entries) = ledger();
        assert!(is_noticed(&ledger).await);
    }

    #[tokio::test]
    async fn a_writer_that_fails_and_then_hangs_is_noticed() {
        // The entries are gone, but nothing says that the writer has ended.
        let (ledger, entries) = ledger();
        drop(entries);
        assert!(is_noticed(&ledger).await);
    }
}
