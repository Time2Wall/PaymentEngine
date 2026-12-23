//! Runs the server until Ctrl-C or SIGTERM, then prints the accounts as CSV.
//!
//! The accounts are kept in a database, so the next start continues with them.
//! `log.rs` holds everything it can write to standard error.

use std::{
    env, io,
    net::SocketAddr,
    path::Path,
    process::{self, ExitCode},
};

use server::{Limits, Message, log};
use tokio::{
    net::{TcpListener, TcpSocket},
    runtime::Runtime,
    signal,
    sync::oneshot,
};

// Tests of the program itself always unwind, so only the real one is checked.
#[cfg(not(any(test, panic = "abort")))]
compile_error!("a panic must end the whole server, see decision 12 in DECISIONS.md");

/// Reachable from this machine only, because senders are not authenticated.
const DEFAULT_ADDRESS: &str = "127.0.0.1:7878";

/// Created in the current folder when it does not exist.
const DEFAULT_DATABASE: &str = "payments.db";

fn main() -> ExitCode {
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            log(&Message::Start(error.kind()));
            return ExitCode::FAILURE;
        }
    };
    let status = runtime.block_on(serve());
    // Does not wait for a thread that is stuck on a disk that never answers.
    runtime.shutdown_background();
    status
}

async fn serve() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let address = arguments
        .next()
        .map_or(Some(DEFAULT_ADDRESS.into()), |address| {
            address.into_string().ok()
        });
    let database = arguments.next().unwrap_or_else(|| DEFAULT_DATABASE.into());
    let (Some(Ok(address)), None) = (address.map(|address| address.parse()), arguments.next())
    else {
        log(&Message::Usage);
        return ExitCode::from(2);
    };
    let limits = Limits::default();
    let (listener, stop) = match (listen(address, limits.connections), stop_signal()) {
        (Ok(listener), Ok(stop)) => (listener, stop),
        (Err(error), _) | (_, Err(error)) => {
            log(&Message::Start(error.kind()));
            return ExitCode::FAILURE;
        }
    };
    if let Ok(address) = listener.local_addr() {
        log(&Message::Listening(address));
    }

    let run = server::run(listener, Path::new(&database), limits, stop);
    let outcome = match run.await {
        Ok(outcome) => outcome,
        Err(error) => {
            log(&Message::Database(error));
            return ExitCode::FAILURE;
        }
    };
    log(&Message::Finished(outcome.finished, outcome.failed));
    if let Err(error) = wire::write_accounts(io::stdout().lock(), outcome.accounts) {
        log(&Message::Output(error.kind()));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Lets as many connections wait as the server takes at once, if the system allows it.
/// After a restart all senders come back together, before the accounts are restored.
fn listen(address: SocketAddr, connections: usize) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    // Lets the server restart while old connections are still closing.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(u32::try_from(connections).unwrap_or(u32::MAX))
}

/// Completes on the first signal. The second one ends the program at once, whatever it
/// is waiting for. Like a crash, that loses nothing that was confirmed.
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    let mut signals = Signals::new()?;
    let (first, stop) = oneshot::channel();
    tokio::spawn(async move {
        signals.next().await;
        first.send(()).ok();
        signals.next().await;
        process::exit(1);
    });
    Ok(async {
        stop.await.ok();
    })
}

/// Ctrl-C, and the signal that service managers send.
#[cfg(unix)]
struct Signals {
    interrupt: signal::unix::Signal,
    terminate: signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn new() -> io::Result<Self> {
        use signal::unix::{SignalKind, signal};

        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }
}

/// Ctrl-C.
#[cfg(windows)]
struct Signals(signal::windows::CtrlC);

#[cfg(windows)]
impl Signals {
    fn new() -> io::Result<Self> {
        signal::windows::ctrl_c().map(Self)
    }

    async fn next(&mut self) {
        self.0.recv().await;
    }
}
