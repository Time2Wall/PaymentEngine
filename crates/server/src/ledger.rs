//! The accounts that all connections share.

use std::{
    collections::HashSet,
    sync::{Mutex, MutexGuard, PoisonError},
};

use engine::{Account, ClientId, Engine, Rejection, Transaction, TxId};

/// More shards let more threads work at once, and shorten the pause when one
/// shard's table of deposits grows.
const SHARDS: usize = 16;

/// All accounts, split by client so that threads rarely wait for each other.
///
/// This works because a dispute must name the owner of its deposit, so no
/// transaction ever needs two shards.
#[derive(Default)]
pub struct Ledger {
    shards: [Mutex<Shard>; SHARDS],
}

#[derive(Default)]
struct Shard {
    engine: Engine,
    /// Applied withdrawals. A sender that lost its connection cannot know whether
    /// its last row arrived, so sending it again must not pay out twice.
    withdrawals: HashSet<TxId>,
}

impl Ledger {
    /// Applies one transaction. Holds a lock only while calculating.
    pub fn apply(&self, transaction: Transaction) -> Result<(), Rejection> {
        let shard = usize::from(transaction.client().0) % SHARDS;
        #[expect(clippy::indexing_slicing, reason = "a remainder is a valid index")]
        let mut shard = lock(&self.shards[shard]);

        let Transaction::Withdrawal { tx, .. } = transaction else {
            return shard.engine.apply(transaction);
        };
        if shard.withdrawals.contains(&tx) {
            return Err(Rejection::DuplicateTransaction);
        }
        shard.engine.apply(transaction)?;
        shard.withdrawals.insert(tx);
        Ok(())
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
