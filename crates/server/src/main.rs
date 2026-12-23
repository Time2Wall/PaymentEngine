//! Runs the server until Ctrl-C or SIGTERM, then prints the accounts as CSV.
//!
//! The accounts are kept in a database, so the next start continues with them.
//! Standard error never contains amounts, balances or ids.

use std::{
    env,
    io::{self, Write},
    net::SocketAddr,
    path::Path,
    process::ExitCode,
};

use server::Limits;
use tokio::{
    net::{TcpListener, TcpSocket},
    signal,
};

/// Reachable from this machine only, because senders are not authenticated.
const DEFAULT_ADDRESS: &str = "127.0.0.1:7878";

/// Created in the current folder when it does not exist.
const DEFAULT_DATABASE: &str = "payments.db";

#[tokio::main]
async fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let address = arguments
        .next()
        .map_or(Some(DEFAULT_ADDRESS.into()), |address| {
            address.into_string().ok()
        });
    let database = arguments.next().unwrap_or_else(|| DEFAULT_DATABASE.into());
    let (Some(Ok(address)), None) = (address.map(|address| address.parse()), arguments.next())
    else {
        writeln!(
            io::stderr(),
            "E001: expected an address and a database file, such as {DEFAULT_ADDRESS} {DEFAULT_DATABASE}"
        )
        .ok();
        return ExitCode::from(2);
    };
    let limits = Limits::default();
    let (listener, stop) = match (listen(address, limits.connections), stop_signal()) {
        (Ok(listener), Ok(stop)) => (listener, stop),
        (Err(error), _) | (_, Err(error)) => {
            writeln!(
                io::stderr(),
                "E006: the server cannot start: {}",
                error.kind()
            )
            .ok();
            return ExitCode::FAILURE;
        }
    };
    if let Ok(address) = listener.local_addr() {
        writeln!(io::stderr(), "listening on {address}").ok();
    }

    let run = server::run(listener, Path::new(&database), limits, stop);
    let outcome = match run.await {
        Ok(outcome) => outcome,
        Err(error) => {
            writeln!(io::stderr(), "E008: the database cannot be used: {error}").ok();
            return ExitCode::FAILURE;
        }
    };
    writeln!(
        io::stderr(),
        "{} connections finished, {} failed",
        outcome.finished,
        outcome.failed
    )
    .ok();
    if let Err(error) = wire::write_accounts(io::stdout().lock(), outcome.accounts) {
        writeln!(
            io::stderr(),
            "E004: the output cannot be written: {}",
            error.kind()
        )
        .ok();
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

/// Completes on Ctrl-C, or on the signal that service managers send.
#[cfg(unix)]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    use signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Completes on Ctrl-C.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the Unix version can fail")]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    Ok(async {
        signal::ctrl_c().await.ok();
    })
}
