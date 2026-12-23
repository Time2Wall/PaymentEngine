//! The accounts that all connections share.

use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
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
    connection: u64,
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
        let (sender, entries) = mpsc::unbounded_channel();
        let ledger = Self {
            shards: Default::default(),
            journal: sender,
        };
        journal.replay(|transaction| ledger.shard(transaction).apply(transaction))?;
        Ok((ledger, spawn_blocking(|| journal.write(entries))))
    }

    /// Counts one row of this client, and returns how long it has to wait.
    pub fn pace(&self, transaction: Transaction, rows_per_second: u32) -> Duration {
        let mut shard = self.shard(transaction);
        let client = shard.clients.entry(transaction.client()).or_default();
        client.pace.next(rows_per_second)
    }

    /// Applies one transaction, of which `line` is the text, or returns the code of
    /// the reason why not. It is only safe on disk after [`Ledger::saved`].
    ///
    /// `connection` counts up. A sender that lost its connection repeats its last row
    /// on a new one, so what the old one still holds must not be applied any more.
    pub fn apply(
        &self,
        connection: u64,
        transaction: Transaction,
        line: &str,
    ) -> Result<(), &'static str> {
        let mut shard = self.shard(transaction);
        let client = shard.clients.entry(transaction.client()).or_default();
        if connection < client.connection {
            return Err("R009");
        }
        client.connection = connection;
        shard.apply(transaction).map_err(Rejection::code)?;
        // Sent before the lock is released, so one client's transactions are stored
        // in the order they were applied. If writing has failed, `saved` reports it.
        self.journal.send(Entry::Applied(line.to_owned())).ok();
        Ok(())
    }

    /// Waits until everything applied so far is on disk. That includes what other
    /// connections applied, because this connection's answers may depend on it.
    pub async fn saved(&self) -> io::Result<()> {
        let (done, saved) = oneshot::channel();
        self.journal.send(Entry::Barrier(done)).ok();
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
