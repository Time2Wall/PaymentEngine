//! The accounts that all connections share.

use std::{
    collections::{BTreeMap, HashSet},
    io,
    net::IpAddr,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use engine::{Account, ClientId, Engine, Rejection, Transaction, TxId};
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    journal::{DatabaseError, Entry, Journal},
    pace::Pace,
};

/// More shards let more threads work at once, and shorten the pause when one
/// shard's table of deposits grows. A repeated id is noticed within one shard, so
/// another number, or a stricter rule in the engine, could refuse stored rows.
const SHARDS: usize = 16;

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
}

#[derive(Default)]
struct Shard {
    engine: Engine,
    /// Applied withdrawals. A sender that lost its connection cannot know whether
    /// its last row arrived, so sending it again must not pay out twice.
    withdrawals: HashSet<TxId>,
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
        if self.withdrawals.contains(&tx) {
            return Err(Rejection::DuplicateTransaction);
        }
        self.engine.apply(transaction)?;
        self.withdrawals.insert(tx);
        Ok(())
    }
}

impl Ledger {
    /// Restores the accounts from the database, and starts the thread that writes
    /// to it. The thread ends when the ledger is dropped, or when writing fails.
    pub fn open(
        database: &Path,
    ) -> Result<(Self, JoinHandle<Result<(), DatabaseError>>), DatabaseError> {
        let journal = Journal::open(database)?;
        let last_connection = journal.last_connection()?;
        let (sender, entries) = mpsc::unbounded_channel();
        let ledger = Self {
            shards: Default::default(),
            journal: sender,
            last_connection,
        };
        journal.replay(|transaction| ledger.shard(transaction).apply(transaction))?;
        Ok((ledger, spawn_blocking(|| journal.write(entries))))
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

/// A panic elsewhere must not stop every later connection. The data is still
/// sound, because the engine changes an account only after every check.
fn lock(shard: &Mutex<Shard>) -> MutexGuard<'_, Shard> {
    shard.lock().unwrap_or_else(PoisonError::into_inner)
}
