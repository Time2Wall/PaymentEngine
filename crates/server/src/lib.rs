//! Takes transactions from many connections at once into one set of accounts, and
//! keeps them in a database.

mod connection;
mod journal;
mod ledger;
mod log;
mod pace;

use std::{
    io::{self, Write},
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use engine::{Account, ClientId};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::{JoinError, JoinHandle, JoinSet, spawn_blocking},
    time::{sleep, timeout},
};

pub use crate::{
    journal::DatabaseError,
    log::{Message, log},
};
use crate::{
    ledger::Ledger,
    pace::{Refused, Sender, Senders},
};

/// What one sender, or all of them together, may use. A rate of 0 means no limit.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Open connections. More wait in the operating system's queue.
    pub connections: usize,
    /// Open connections from one address. More are refused.
    pub connections_per_address: usize,
    /// New connections a second from one address. More are refused.
    pub connection_rate: u32,
    /// Lines a second from one address, over all its connections. Above this rate the
    /// server reads more slowly, and nothing is refused.
    pub address_rate: u32,
    /// Rows a second for one client. Works like the rate of an address.
    pub client_rate: u32,
    /// Bytes in one line. The longest useful line is far shorter.
    pub line_length: u64,
    /// How long a sender may take for one line, or for reading its answers.
    pub idle: Duration,
    /// How long a sender that still sends gets to read its last answers.
    pub linger: Duration,
    /// How long connections get to finish when the server stops.
    pub shutdown: Duration,
    /// How long the disk may take to save. After that the server stops.
    pub disk: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 10_000,
            connections_per_address: 1_000,
            connection_rate: 1_000,
            address_rate: 20_000,
            client_rate: 1_000,
            line_length: 1024,
            idle: Duration::from_mins(1),
            linger: Duration::from_secs(3),
            shutdown: Duration::from_secs(8),
            disk: Duration::from_secs(30),
        }
    }
}

/// What is left when the server has stopped.
pub struct Outcome {
    /// All accounts, ordered by client.
    pub accounts: Vec<(ClientId, Account)>,
    /// Connections that ended normally.
    pub finished: u64,
    /// Connections that broke, stalled or were refused.
    pub failed: u64,
}

/// Restores the accounts from `database`, serves connections until `stop`
/// completes, and then lets them finish.
///
/// # Errors
///
/// Returns the error when the database cannot be used. The server stops at once,
/// because it could no longer keep what it promises. After
/// [`DatabaseError::Stalled`], a thread still waits for the disk, so the caller must
/// not wait for the runtime to end.
pub async fn run(
    listener: TcpListener,
    database: &Path,
    limits: Limits,
    stop: impl Future<Output = ()>,
) -> Result<Outcome, DatabaseError> {
    let (ledger, mut writer) = open(database, limits.disk).await?;
    let ledger = Arc::new(ledger);
    let (stop_connections, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut outcome = Outcome {
        accounts: Vec::new(),
        finished: 0,
        failed: 0,
    };

    let mut number = ledger.last_connection;
    ledger.record("started".into(), None, None);
    let mut senders = Senders::default();
    let mut warned = false;
    let mut stalled = Box::pin(ledger.stalled(limits.disk));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            written = &mut writer => {
                return Err(written.map_or(None, Result::err).unwrap_or(DatabaseError::Stopped));
            }
            () = &mut stalled => return Err(DatabaseError::Stalled),
            accepted = listener.accept(), if connections.len() < limits.connections => {
                match accepted {
                    Ok((stream, address)) => {
                        // Looking at everyone is only worth it once most have left.
                        if senders.len() > connections.len().saturating_mul(2) {
                            senders.forget_idle();
                        }
                        let Some(sender) = admit(&mut senders, address, &ledger, &limits) else {
                            stream.into_std().and_then(|mut it| it.write_all(b"E009\n")).ok();
                            outcome.failed = outcome.failed.saturating_add(1);
                            continue;
                        };
                        // The system hands them over in the order they were established.
                        number = number.saturating_add(1);
                        ledger.record("opened".into(), Some(number), Some(address.ip()));
                        let ledger = Arc::clone(&ledger);
                        let stopping = stopping.clone();
                        connections.spawn(serve(stream, number, sender, ledger, limits, stopping));
                    }
                    Err(error) => {
                        if !warned {
                            log(&Message::Accept(error.raw_os_error().unwrap_or_default()));
                            warned = true;
                        }
                        // Usually too many open files. Connections that end free some.
                        sleep(Duration::from_millis(100)).await;
                    }
                }
            }
            Some(ended) = connections.join_next() => outcome.count(&ended),
        }
    }

    drop(listener);
    stop_connections.send_replace(true);
    let finish = async {
        while let Some(ended) = connections.join_next().await {
            outcome.count(&ended);
        }
    };
    if timeout(limits.shutdown, finish).await.is_err() {
        outcome.failed = outcome.failed.saturating_add(connections.len() as u64);
        // Also waits for the tasks to end, so no account changes after this.
        connections.shutdown().await;
    }
    outcome.accounts = ledger.accounts();
    ledger.record("stopped".into(), None, None);
    // Without the ledger, the writer stores what is left and ends.
    drop(stalled);
    drop(ledger);
    let written = timeout(limits.disk, writer).await;
    written
        .map_err(|_| DatabaseError::Stalled)?
        .unwrap_or(Err(DatabaseError::Stopped))?;
    Ok(outcome)
}

/// Opens the ledger on a thread of its own, because a disk that does not answer would
/// hold this one. Restoring many accounts may take long, but not without progress.
async fn open(
    database: &Path,
    limit: Duration,
) -> Result<(Ledger, JoinHandle<Result<(), DatabaseError>>), DatabaseError> {
    let restored = Arc::new(AtomicU64::new(0));
    let (database, progress) = (database.to_owned(), Arc::clone(&restored));
    let mut opening = spawn_blocking(move || Ledger::open(&database, &progress));
    loop {
        let before = restored.load(Ordering::Relaxed);
        if let Ok(opened) = timeout(limit, &mut opening).await {
            return opened.unwrap_or(Err(DatabaseError::Stopped));
        }
        if restored.load(Ordering::Relaxed) == before {
            return Err(DatabaseError::Stalled);
        }
    }
}

/// Decides whether one more connection from this address is fair to the others.
fn admit(
    senders: &mut Senders,
    address: SocketAddr,
    ledger: &Ledger,
    limits: &Limits,
) -> Option<Sender> {
    let address = address.ip();
    let (connections, rate) = (limits.connections_per_address, limits.connection_rate);
    match senders.connect(address, connections, rate) {
        Ok(sender) => Some(sender),
        Err(Refused::TooMany) => {
            ledger.record("refused".into(), None, Some(address));
            None
        }
        // Not recorded, or someone could fill the disk by knocking.
        Err(Refused::TooOften) => None,
    }
}

/// Serves one connection and records how it ended.
async fn serve(
    stream: TcpStream,
    number: i64,
    sender: Sender,
    ledger: Arc<Ledger>,
    limits: Limits,
    stopping: watch::Receiver<bool>,
) -> io::Result<()> {
    let ended = connection::serve(stream, number, sender, &ledger, limits, stopping).await;
    let event = match &ended {
        Ok(()) => "finished".into(),
        Err(error) => format!("failed: {}", error.kind()),
    };
    ledger.record(event, Some(number), None);
    ended
}

impl Outcome {
    fn count(&mut self, ended: &Result<io::Result<()>, JoinError>) {
        let counter = match ended {
            Ok(Ok(())) => &mut self.finished,
            _ => &mut self.failed,
        };
        *counter = counter.saturating_add(1);
    }
}
