//! Keeps every applied transaction in a SQLite database, so that a crash loses
//! nothing a sender was told.
//!
//! The database holds what happened, not the balances. A start applies it again
//! from the beginning, so the rules of money stay in the engine alone.

use std::{path::Path, time::Duration};

use engine::{Rejection, Transaction};
use rusqlite::{Connection, ffi};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

/// Why the database cannot be used. Never repeats what is stored in it.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// SQLite reported an error, such as a full disk.
    #[error("{0}")]
    Sqlite(ffi::Error),
    /// A stored transaction cannot be read, or cannot be applied again.
    #[error("it holds something this program did not write")]
    Foreign,
    /// The thread that writes ended without a reason.
    #[error("writing stopped")]
    Stopped,
}

impl From<rusqlite::Error> for DatabaseError {
    fn from(error: rusqlite::Error) -> Self {
        // The full message can repeat stored values, so only the cause is kept.
        error
            .sqlite_error()
            .map_or(Self::Foreign, |cause| Self::Sqlite(*cause))
    }
}

/// What connections send to the thread that writes.
pub enum Entry {
    /// The text of an applied transaction.
    Applied(String),
    /// Asks to be told when everything sent before it is safely on disk.
    Barrier(oneshot::Sender<()>),
}

pub struct Journal(Connection);

impl Journal {
    /// Opens the database, or creates one that only this user can read.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        // SQLite keeps nothing on disk for some names, such as `:memory:` or none at
        // all. With a folder in front, every name is a file.
        let path = Path::new(".").join(path);
        #[cfg(unix)]
        {
            use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
            // If this fails, SQLite fails too and says why.
            let mut options = OpenOptions::new();
            options.create(true).append(true).mode(0o600);
            options.open(&path).ok();
        }
        let connection = Connection::open(path)?;
        // A database in use stays in use, so waiting for it would only hide that.
        connection.busy_timeout(Duration::ZERO)?;
        // EXCLUSIVE keeps a second server away. FULL waits for the disk on every
        // commit, so a power cut loses nothing either.
        connection.execute_batch(
            "PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS applied (
                 position INTEGER PRIMARY KEY,
                 type TEXT NOT NULL,
                 client INTEGER NOT NULL,
                 tx INTEGER NOT NULL,
                 amount TEXT
             ) STRICT;",
        )?;
        Ok(Self(connection))
    }

    /// Hands every stored transaction to `apply`, oldest first.
    pub fn replay(
        &self,
        mut apply: impl FnMut(Transaction) -> Result<(), Rejection>,
    ) -> Result<(), DatabaseError> {
        let mut query = self.0.prepare(
            "SELECT concat_ws(',', type, client, tx, amount) FROM applied ORDER BY position",
        )?;
        let mut rows = query.query(())?;
        while let Some(row) = rows.next()? {
            let line = row
                .get_ref(0)?
                .as_str()
                .map_err(|_| DatabaseError::Foreign)?;
            let transaction =
                wire::parse_row(line.split(',')).map_err(|_| DatabaseError::Foreign)?;
            apply(transaction).map_err(|_| DatabaseError::Foreign)?;
        }
        Ok(())
    }

    /// Writes until every sender of entries is gone. Blocks its thread.
    ///
    /// Waiting for the disk is slow, so everything that arrived during one wait is
    /// written together in the next.
    pub fn write(
        mut self,
        mut entries: mpsc::UnboundedReceiver<Entry>,
    ) -> Result<(), DatabaseError> {
        let mut waiting = Vec::new();
        while let Some(first) = entries.blocking_recv() {
            let batch = self.0.transaction()?;
            let mut insert = batch.prepare(
                "INSERT INTO applied (type, client, tx, amount)
                 VALUES (?1, ?2, ?3, CASE WHEN ?1 IN ('deposit', 'withdrawal') THEN ?4 END)",
            )?;
            // This ends, because connections stop sending until their barrier opens.
            let mut next = Some(first);
            while let Some(entry) = next {
                match entry {
                    Entry::Applied(line) => {
                        let mut fields = line.split(',').map(str::trim);
                        let mut field = || fields.next().unwrap_or_default();
                        insert.execute((field(), field(), field(), field()))?;
                    }
                    Entry::Barrier(done) => waiting.push(done),
                }
                next = entries.try_recv().ok();
            }
            drop(insert);
            batch.commit()?;
            for done in waiting.drain(..) {
                // The connection may be gone. Its rows are stored all the same.
                done.send(()).ok();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_barrier_never_opens_when_its_commit_fails() {
        let journal = Journal(Connection::open_in_memory().unwrap());
        // A deferred key is checked by the commit, the last moment saving can fail.
        let refuse = "CREATE TABLE applied (type, client, tx, amount);
            CREATE TABLE empty (id INTEGER PRIMARY KEY);
            CREATE TABLE broken (id REFERENCES empty DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER full AFTER INSERT ON applied
            BEGIN INSERT INTO broken VALUES (1); END";
        journal.0.execute_batch(refuse).unwrap();
        let (sender, entries) = mpsc::unbounded_channel();
        let (done, mut saved) = oneshot::channel();
        sender.send(Entry::Applied("deposit,1,1,1".into())).ok();
        sender.send(Entry::Barrier(done)).ok();
        drop(sender);

        let error = journal.write(entries).unwrap_err().to_string();
        assert_eq!(error, "Error code 787: constraint failed");
        assert!(saved.try_recv().is_err());
    }
}
