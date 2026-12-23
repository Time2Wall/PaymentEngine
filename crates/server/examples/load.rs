//! Measures a running server: opens many connections, then sends rows on all of
//! them at once, waiting for each answer.
//!
//! `cargo run --release -p server --example load -- 127.0.0.1:7878 1000 100`

#![expect(clippy::print_stdout, reason = "its output is only measurements")]

use std::{
    env,
    error::Error,
    io,
    net::{Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpSocket, TcpStream},
    task::JoinSet,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut arguments = env::args().skip(1);
    let mut next = || arguments.next().ok_or("expected: address connections rows");
    let address: SocketAddr = next()?.parse()?;
    let connections: u32 = next()?.parse()?;
    let rows: u32 = next()?.parse()?;

    let mut opening = JoinSet::new();
    for sender in 0..connections {
        opening.spawn(connect(address, sender));
    }
    let mut streams = Vec::new();
    while let Some(stream) = opening.join_next().await {
        streams.push(stream??);
    }
    println!("{} connections open", streams.len());

    let start = Instant::now();
    let mut senders = JoinSet::new();
    for (sender, stream) in (0..connections).zip(streams) {
        senders.spawn(send(stream, sender, rows));
    }
    let mut waits = Vec::new();
    while let Some(sender) = senders.join_next().await {
        waits.extend(sender??);
    }
    let elapsed = start.elapsed();

    waits.sort_unstable();
    println!("{} rows applied in {elapsed:.2?}", waits.len());
    for percent in [50, 99, 100] {
        let index = waits
            .len()
            .saturating_mul(percent)
            .div_ceil(100)
            .saturating_sub(1);
        println!(
            "{percent}% answered within {:.2?}",
            waits.get(index).unwrap_or(&elapsed)
        );
    }
    Ok(())
}

/// Connects from one of a hundred local addresses, as different machines would, because
/// the server limits each address. Only Linux has them all without any setup.
async fn connect(address: SocketAddr, sender: u32) -> io::Result<TcpStream> {
    let socket = TcpSocket::new_v4()?;
    if cfg!(target_os = "linux") && address.ip().is_loopback() {
        let host = Ipv4Addr::from_bits(0x7F00_0001_u32.saturating_add(sender % 100));
        socket.bind((host, 0).into())?;
    }
    socket.connect(address).await
}

/// Deposits 1 per row and returns how long each answer took.
async fn send(
    mut stream: TcpStream,
    sender: u32,
    rows: u32,
) -> Result<Vec<Duration>, Box<dyn Error + Send + Sync>> {
    stream.set_nodelay(true)?;
    let (input, mut output) = stream.split();
    let mut answers = BufReader::new(input).lines();
    output.write_all(b"type,client,tx,amount\n").await?;

    let mut waits = Vec::new();
    for row in 0..rows {
        let tx = sender.wrapping_mul(rows).wrapping_add(row);
        let line = format!("deposit,{},{tx},1\n", sender % 65_536);
        let start = Instant::now();
        output.write_all(line.as_bytes()).await?;
        let answer = answers.next_line().await?.unwrap_or_default();
        waits.push(start.elapsed());
        if !answer.ends_with(",ok") {
            return Err(format!("not applied: {answer}").into());
        }
    }
    output.shutdown().await?;
    Ok(waits)
}
