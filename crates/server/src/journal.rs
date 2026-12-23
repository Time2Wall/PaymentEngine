//! Keeps every answered row in a SQLite database, so that a crash loses nothing a
//! sender was told, and every balance and every refusal can be explained later.
//!
//! The database holds what happened, not the balances. A start applies it again
//! from the beginning, so the rules of money stay in the engine alone.

use std::{
    net::IpAddr,
    path::Path,
    time::{Duration, SystemTime},
};

use engine::{Rejection, Transaction};
use rusqlite::{Connection, OptionalExtension, ffi};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::progress::Progress;

/// Entries that are written together at most, so that no commit takes long on a slow
/// disk.
const BATCH: usize = 50_000;

/// Marks a database as this program's, in the place SQLite has for it. The bytes read
/// `PAYM`.
const APPLICATION: i32 = 0x5041_594D;

/// Times are in milliseconds since 1970. The triggers keep the records from being
/// changed by mistake. They do not stop someone who may write to the file.
const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS answers (
        position INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        connection INTEGER NOT NULL,
        type TEXT,
        client INTEGER,
        tx INTEGER,
        amount TEXT,
        answer TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS events (
        position INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        event TEXT NOT NULL,
        connection INTEGER,
        address TEXT
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS answers_no_update BEFORE UPDATE ON answers
        BEGIN SELECT raise(ABORT, 'records stay as they are'); END;
    CREATE TRIGGER IF NOT EXISTS answers_no_delete BEFORE DELETE ON answers
        BEGIN SELECT raise(ABORT, 'records stay as they are'); END;
    CREATE TRIGGER IF NOT EXISTS events_no_update BEFORE UPDATE ON events
        BEGIN SELECT raise(ABORT, 'records stay as they are'); END;
    CREATE TRIGGER IF NOT EXISTS events_no_delete BEFORE DELETE ON events
        BEGIN SELECT raise(ABORT, 'records stay as they are'); END;
";

/// Reads in the order of the primary key, so nothing has to be sorted.
const REPLAY: &str = "SELECT concat_ws(',', type, client, tx, amount) FROM answers
    WHERE answer = 'ok' ORDER BY position";

/// Starts at the end, where the newest connection is only a few records away.
const LAST_CONNECTION: &str = "SELECT connection FROM events
    WHERE event = 'opened' ORDER BY position DESC LIMIT 1";

/// Why the database cannot be used. Never repeats what is stored in it.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// SQLite reported an error, such as a full disk.
    #[error("{0}")]
    Sqlite(ffi::Error),
    /// A stored transaction cannot be read, or cannot be applied again.
    #[error("it holds something this program did not write")]
    Foreign,
    /// Nothing moved on for [`crate::Limits::disk`].
    #[error("the disk does not answer")]
    Stalled,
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
    /// A row with its answer. The text is missing when it is not a transaction,
    /// because it could contain anything.
    Answered {
        at: SystemTime,
        connection: i64,
        row: Option<String>,
        answer: &'static str,
    },
    /// Something else that happened, to the server or to one connection.
    Happened {
        at: SystemTime,
        event: String,
        connection: Option<i64>,
        address: Option<IpAddr>,
    },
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
        // EXCLUSIVE keeps a second server away.
        connection.execute_batch("PRAGMA locking_mode = EXCLUSIVE")?;
        if !is_ours(&connection)? {
            return Err(DatabaseError::Foreign);
        }
        // Only now, because the journal mode is kept in the file, and a database that
        // was refused must stay as it was. FULL waits for the disk on every commit, so
        // a power cut loses nothing either.
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;",
        )?;
        // Together, so that a crash cannot leave the mark without the tables.
        connection.execute_batch(&format!(
            "BEGIN; PRAGMA application_id = {APPLICATION}; {TABLES} COMMIT;"
        ))?;
        Ok(Self(connection))
    }

    /// Hands every stored transaction to `apply`, oldest first.
    pub fn replay(
        &self,
        mut apply: impl FnMut(Transaction) -> Result<(), Rejection>,
    ) -> Result<(), DatabaseError> {
        let mut query = self.0.prepare(REPLAY)?;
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

    /// The number of the newest connection that was ever opened.
    pub fn last_connection(&self) -> Result<i64, DatabaseError> {
        let number = self.0.query_row(LAST_CONNECTION, (), |row| row.get(0));
        Ok(number.optional()?.unwrap_or(0))
    }

    /// Writes until every sender of entries is gone. Blocks its thread.
    ///
    /// Waiting for the disk is slow, so everything that arrived during one wait is
    /// written together in the next.
    pub fn write(
        mut self,
        mut entries: mpsc::UnboundedReceiver<Entry>,
        progress: &Progress,
    ) -> Result<(), DatabaseError> {
        let mut waiting = Vec::new();
        while let Some(first) = entries.blocking_recv() {
            let batch = self.0.transaction()?;
            let mut insert_answer = batch.prepare(
                "INSERT INTO answers (at, connection, answer, type, client, tx, amount)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                     CASE WHEN ?4 IN ('deposit', 'withdrawal') THEN ?7 END)",
            )?;
            let mut insert_event = batch.prepare(
                "INSERT INTO events (at, event, connection, address) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut next = Some(first);
            let mut room = BATCH;
            while let Some(entry) = next {
                match entry {
                    Entry::Answered {
                        at,
                        connection,
                        row,
                        answer,
                    } => {
                        let mut fields = row.iter().flat_map(|row| row.split(',')).map(str::trim);
                        let mut field = || fields.next();
                        insert_answer.execute((
                            milliseconds(at),
                            connection,
                            answer,
                            field(),
                            field(),
                            field(),
                            field(),
                        ))?;
                    }
                    Entry::Happened {
                        at,
                        event,
                        connection,
                        address,
                    } => {
                        let address = address.map(|address| address.to_string());
                        insert_event.execute((milliseconds(at), event, connection, address))?;
                    }
                    Entry::Barrier(done) => waiting.push(done),
                }
                progress.step();
                room = room.saturating_sub(1);
                next = (room > 0).then(|| entries.try_recv().ok()).flatten();
            }
            drop((insert_answer, insert_event));
            batch.commit()?;
            progress.step();
            for done in waiting.drain(..) {
                // The connection may be gone. Its rows are stored all the same.
                done.send(()).ok();
            }
        }
        Ok(())
    }
}

/// Whether this program made the database, or it is new. Only reads.
fn is_ours(connection: &Connection) -> Result<bool, DatabaseError> {
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(TABLES)?;
    let expected = tables(&expected)?;
    // Another table means another program, or an earlier version of this one. Its
    // payments would be missing without a word.
    let found = tables(connection)?;
    let mark: i32 = connection.query_row("PRAGMA application_id", (), |row| row.get(0))?;
    Ok(match mark {
        APPLICATION => found == expected,
        // A new database, or one from before there was a mark.
        0 => found.iter().all(|table| expected.contains(table)),
        _ => false,
    })
}

/// The definitions of all tables, except those that SQLite adds itself, for example
/// after `ANALYZE`. It reserves the names that start with `sqlite_`.
fn tables(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut query = connection.prepare(
        "SELECT sql FROM sqlite_schema
         WHERE type = 'table' AND name NOT LIKE 'sqlite~_%' ESCAPE '~' ORDER BY name",
    )?;
    query.query_map((), |row| row.get(0))?.collect()
}

fn milliseconds(at: SystemTime) -> i64 {
    let since = at.duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| {
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_barrier_never_opens_when_its_commit_fails() {
        let journal = Journal(Connection::open_in_memory().unwrap());
        // A deferred key is checked by the commit, the last moment saving can fail.
        let refuse = "CREATE TABLE empty (id INTEGER PRIMARY KEY);
            CREATE TABLE broken (id REFERENCES empty DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER full AFTER INSERT ON answers
            BEGIN INSERT INTO broken VALUES (1); END";
        journal.0.execute_batch(TABLES).unwrap();
        journal.0.execute_batch(refuse).unwrap();
        let (sender, entries) = mpsc::unbounded_channel();
        let (done, mut saved) = oneshot::channel();
        let row = Entry::Answered {
            at: SystemTime::now(),
            connection: 1,
            row: Some("deposit,1,1,1".into()),
            answer: "ok",
        };
        sender.send(row).ok();
        sender.send(Entry::Barrier(done)).ok();
        drop(sender);

        let error = journal
            .write(entries, &Progress::default())
            .unwrap_err()
            .to_string();
        assert_eq!(error, "Error code 787: constraint failed");
        assert!(saved.try_recv().is_err());
    }

    #[test]
    fn a_long_queue_is_saved_in_several_commits() {
        let journal = Journal(Connection::open_in_memory().unwrap());
        journal.0.execute_batch(TABLES).unwrap();
        let (sender, entries) = mpsc::unbounded_channel();
        for _ in 0..=BATCH {
            let entry = Entry::Answered {
                at: SystemTime::now(),
                connection: 1,
                row: None,
                answer: "R001",
            };
            sender.send(entry).ok();
        }
        drop(sender);
        let progress = Progress::default();
        journal.write(entries, &progress).unwrap();
        // Every entry is a step, and so is each of the two commits.
        assert_eq!(progress.steps(), BATCH as u64 + 1 + 2);
    }

    #[test]
    fn queries_follow_the_primary_key_and_sort_nothing() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(TABLES).unwrap();
        for (query, plan) in [(REPLAY, "SCAN answers"), (LAST_CONNECTION, "SCAN events")] {
            let mut explain = connection
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let steps = explain
                .query_map((), |row| row.get::<_, String>(3))
                .unwrap();
            // Sorting would be a second step.
            assert_eq!(steps.collect::<Result<Vec<_>, _>>().unwrap(), [plan]);
        }
    }
}
