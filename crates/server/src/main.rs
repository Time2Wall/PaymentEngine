//! Runs the server until Ctrl-C or SIGTERM, then prints the accounts as CSV.
//!
//! Standard error never contains amounts, balances or ids.

use std::{
    env,
    io::{self, Write},
    net::SocketAddr,
    process::ExitCode,
};

use server::Limits;
use tokio::{
    net::{TcpListener, TcpSocket},
    signal,
};

/// Reachable from this machine only, because senders are not authenticated.
const DEFAULT_ADDRESS: &str = "127.0.0.1:7878";

/// Connections that may wait to be accepted. Room for a burst of senders.
const BACKLOG: u32 = 1024;

#[tokio::main]
async fn main() -> ExitCode {
    let address = env::args().nth(1);
    let Ok(address) = address.as_deref().unwrap_or(DEFAULT_ADDRESS).parse() else {
        writeln!(
            io::stderr(),
            "E001: expected an address such as {DEFAULT_ADDRESS}"
        )
        .ok();
        return ExitCode::from(2);
    };
    let (listener, stop) = match (listen(address), stop_signal()) {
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

    let outcome = server::run(listener, Limits::default(), stop).await;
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

fn listen(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    // Lets the server restart while old connections are still closing.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(BACKLOG)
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
