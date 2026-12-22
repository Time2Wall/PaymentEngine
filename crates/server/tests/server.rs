//! Runs the server on a free port and talks to it over real connections.

#![expect(
    clippy::unwrap_used,
    reason = "tests should stop at the first surprise"
)]

use std::{
    fmt::Write,
    fs,
    io::{BufRead, BufReader, Read},
    net::SocketAddr,
    process::{Command, Stdio},
    time::Duration,
};

use server::{Limits, Outcome};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::timeout,
};

const HEADER: &str = "type,client,tx,amount\n";

/// Long enough for any answer, short enough to notice a hang.
const PATIENCE: Duration = Duration::from_secs(10);

struct Server {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Outcome>,
}

impl Server {
    async fn start(limits: Limits) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(server::run(listener, limits, async {
            stopped.await.ok();
        }));
        Self {
            address,
            stop,
            task,
        }
    }

    async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.address).await.unwrap()
    }

    /// Sends everything at once, ends the input and returns all answers.
    async fn exchange(&self, input: impl AsRef<[u8]>) -> String {
        let mut stream = self.connect().await;
        stream.write_all(input.as_ref()).await.unwrap();
        stream.shutdown().await.unwrap();
        read_to_end(&mut stream).await
    }

    /// Stops the server and returns its accounts as CSV, with the number of
    /// connections that finished and failed.
    async fn stop(self) -> (String, u64, u64) {
        self.stop.send(()).unwrap();
        let outcome = timeout(PATIENCE, self.task).await.unwrap().unwrap();
        let mut csv = Vec::new();
        wire::write_accounts(&mut csv, outcome.accounts).unwrap();
        (
            String::from_utf8(csv).unwrap(),
            outcome.finished,
            outcome.failed,
        )
    }
}

async fn read_to_end(stream: &mut TcpStream) -> String {
    let mut text = String::new();
    let read = stream.read_to_string(&mut text);
    timeout(PATIENCE, read).await.unwrap().unwrap();
    text
}

async fn read_line(stream: &mut TcpStream) -> String {
    let mut line = Vec::new();
    while !line.ends_with(b"\n") {
        line.push(timeout(PATIENCE, stream.read_u8()).await.unwrap().unwrap());
    }
    String::from_utf8(line).unwrap()
}

fn accounts(rows: &str) -> String {
    format!("client,available,held,total,locked\n{rows}")
}

#[tokio::test]
async fn fixtures_give_the_same_accounts_as_the_program() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");
    for name in [
        "movements",
        "disputes",
        "spacing",
        "header_only",
        "bad_rows",
    ] {
        let server = Server::start(Limits::default()).await;
        let input = fs::read(format!("{folder}/{name}.csv")).unwrap();
        server.exchange(input).await;
        let expected = fs::read_to_string(format!("{folder}/{name}.expected.csv")).unwrap();
        assert_eq!(server.stop().await, (expected, 1, 0), "{name}");
    }
}

#[tokio::test]
async fn every_row_is_answered_in_order() {
    let server = Server::start(Limits::default()).await;
    let rows = "deposit,1,1,5\r\n\ndeposit,1,1,5\nwithdrawal,1,2,9\nnonsense\ndispute,1,1\n";
    let answers = server.exchange(format!("{HEADER}{rows}")).await;
    assert_eq!(answers, "1,ok\n2,R005\n3,R003\n4,R001\n5,ok\n");
}

#[tokio::test]
async fn a_sender_that_waits_gets_its_answer_at_once() {
    let server = Server::start(Limits::default()).await;
    let mut stream = server.connect().await;
    stream.write_all(HEADER.as_bytes()).await.unwrap();
    // The second row arrives in two parts.
    stream.write_all(b"deposit,1,1,5\nwithdr").await.unwrap();
    assert_eq!(read_line(&mut stream).await, "1,ok\n");
    stream.write_all(b"awal,1,2,3\n").await.unwrap();
    assert_eq!(read_line(&mut stream).await, "2,ok\n");
}

#[tokio::test]
async fn many_senders_share_the_accounts_without_losing_a_cent() {
    const SENDERS: u32 = 200;
    const ROUNDS: u32 = 50;

    let server = Server::start(Limits::default()).await;
    let mut streams = Vec::new();
    for _ in 0..SENDERS {
        streams.push(server.connect().await);
    }
    let mut senders = JoinSet::new();
    for (sender, mut stream) in (0..SENDERS).zip(streams) {
        senders.spawn(async move {
            let mut input = HEADER.to_owned();
            for round in 0..ROUNDS {
                // Everyone uses client 1, and a client of their own.
                let (own, tx) = (sender + 2, (sender * ROUNDS + round) * 3);
                writeln!(input, "deposit,1,{tx},0.0003").unwrap();
                writeln!(input, "withdrawal,1,{},0.0001", tx + 1).unwrap();
                writeln!(input, "deposit,{own},{},1", tx + 2).unwrap();
            }
            stream.write_all(input.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            let answers = read_to_end(&mut stream).await;
            assert_eq!(answers.matches(",ok\n").count(), 150, "{answers}");
        });
    }
    while let Some(sender) = senders.join_next().await {
        sender.unwrap();
    }

    let mut expected = accounts("1,2.0000,0.0000,2.0000,false\n");
    for client in 2..SENDERS + 2 {
        writeln!(expected, "{client},50.0000,0.0000,50.0000,false").unwrap();
    }
    assert_eq!(server.stop().await, (expected, u64::from(SENDERS), 0));
}

#[tokio::test]
async fn sending_again_after_a_lost_connection_changes_nothing() {
    let server = Server::start(Limits::default()).await;
    let input = format!("{HEADER}deposit,1,1,5\nwithdrawal,1,2,3\n");
    assert_eq!(server.exchange(&input).await, "1,ok\n2,ok\n");
    assert_eq!(server.exchange(&input).await, "1,R005\n2,R005\n");
    let expected = accounts("1,2.0000,0.0000,2.0000,false\n");
    assert_eq!(server.stop().await.0, expected);
}

#[tokio::test]
async fn an_unfinished_last_row_is_not_applied() {
    let server = Server::start(Limits::default()).await;
    // This could be the start of 100.
    let answers = server.exchange(format!("{HEADER}deposit,1,1,10")).await;
    assert_eq!(answers, "1,R001\n");
    assert_eq!(server.stop().await.0, accounts(""));
}

#[tokio::test]
async fn a_broken_sender_is_told_why_and_does_not_disturb_others() {
    let server = Server::start(Limits::default()).await;
    let mut other = server.connect().await;
    other.write_all(HEADER.as_bytes()).await.unwrap();

    assert_eq!(server.exchange("deposit,1,1,5\n").await, "E003\n");
    let endless = "x".repeat(100_000);
    let answers = server
        .exchange(format!("{HEADER}deposit,1,1,5\n{endless}"))
        .await;
    assert_eq!(answers, "1,ok\nE005\n");

    other.write_all(b"deposit,1,2,1\n").await.unwrap();
    assert_eq!(read_line(&mut other).await, "1,ok\n");
    drop(other);
    let expected = accounts("1,6.0000,0.0000,6.0000,false\n");
    assert_eq!(server.stop().await, (expected, 1, 2));
}

#[tokio::test]
async fn silent_and_slow_senders_are_dropped() {
    let server = Server::start(Limits {
        idle: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let mut busy = server.connect().await;
    busy.write_all(HEADER.as_bytes()).await.unwrap();
    let mut silent = server.connect().await;
    let mut slow = server.connect().await;
    // Each byte arrives in time, but the line as a whole does not.
    let drip = async {
        while slow.write_all(b"t").await.is_ok() {
            busy.write_all(b"dispute,1,1\n").await.unwrap();
            assert!(read_line(&mut busy).await.ends_with(",R006\n"));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let (text, dripped) = tokio::join!(read_to_end(&mut silent), timeout(PATIENCE, drip));
    assert_eq!(text, "");
    assert!(dripped.is_ok(), "the slow sender was never dropped");
    drop(busy);
    let (_, finished, failed) = server.stop().await;
    assert_eq!((finished, failed), (1, 2));
}

#[tokio::test]
async fn a_sender_that_never_reads_is_dropped() {
    let server = Server::start(Limits {
        idle: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let mut stream = server.connect().await;
    stream.write_all(HEADER.as_bytes()).await.unwrap();
    let rows = "x\n".repeat(100_000);
    let flood = async { while stream.write_all(rows.as_bytes()).await.is_ok() {} };
    timeout(PATIENCE, flood)
        .await
        .expect("the sender is dropped");
    assert_eq!(server.stop().await.2, 1);
}

#[tokio::test]
async fn senders_above_the_limit_wait_for_their_turn() {
    let server = Server::start(Limits {
        connections: 1,
        ..Limits::default()
    })
    .await;
    let mut first = server.connect().await;
    first.write_all(HEADER.as_bytes()).await.unwrap();
    first.write_all(b"deposit,1,1,1\n").await.unwrap();
    assert_eq!(read_line(&mut first).await, "1,ok\n");

    let second = server.exchange(format!("{HEADER}deposit,1,2,1\n"));
    tokio::pin!(second);
    let early = timeout(Duration::from_millis(200), &mut second).await;
    assert!(early.is_err(), "the limit is ignored");
    drop(first);
    assert_eq!(second.await, "1,ok\n");
}

#[tokio::test]
async fn stopping_answers_what_was_applied_and_drops_the_rest() {
    let server = Server::start(Limits::default()).await;
    let mut stream = server.connect().await;
    let input = format!("{HEADER}deposit,1,1,5\ndeposit,1,2,7");
    stream.write_all(input.as_bytes()).await.unwrap();
    assert_eq!(read_line(&mut stream).await, "1,ok\n");

    let expected = accounts("1,5.0000,0.0000,5.0000,false\n");
    assert_eq!(server.stop().await, (expected, 1, 0));
    assert_eq!(read_to_end(&mut stream).await, "");
}

#[tokio::test]
async fn stopping_loses_no_answer_of_a_sender_that_reads_late() {
    let server = Server::start(Limits::default()).await;
    let (mut answers, mut input) = server.connect().await.into_split();
    let flood = tokio::spawn(async move {
        input.write_all(HEADER.as_bytes()).await.unwrap();
        let mut tx = 0_u32;
        while input
            .write_all(format!("deposit,1,{tx},1\n").as_bytes())
            .await
            .is_ok()
        {
            tx += 1;
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut text = String::new();
    let read_late = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        answers.read_to_string(&mut text).await.unwrap();
    };
    let ((csv, ..), ()) = tokio::join!(server.stop(), read_late);
    flood.abort();

    let applied = text.matches(",ok\n").count();
    let expected = accounts(&format!("1,{applied}.0000,0.0000,{applied}.0000,false\n"));
    assert_eq!(csv, expected);
}

#[tokio::test]
async fn stopping_does_not_wait_forever() {
    let server = Server::start(Limits {
        shutdown: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let (_never_read, mut input) = server.connect().await.into_split();
    input.write_all(HEADER.as_bytes()).await.unwrap();
    let rows = "x\n".repeat(100_000);
    let flood = async { while input.write_all(rows.as_bytes()).await.is_ok() {} };
    // The sender is stuck, because nobody reads its answers.
    assert!(timeout(Duration::from_secs(1), flood).await.is_err());
    assert_eq!(server.stop().await, (accounts(""), 0, 1));
}

#[cfg(unix)]
#[test]
fn the_program_prints_the_accounts_when_it_is_told_to_stop() {
    let mut program = Command::new(env!("CARGO_BIN_EXE_payments-server"))
        .arg("127.0.0.1:0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut errors = BufReader::new(program.stderr.take().unwrap());
    let mut started = String::new();
    errors.read_line(&mut started).unwrap();
    let address = started.trim().strip_prefix("listening on ").unwrap();

    let mut stream = std::net::TcpStream::connect(address).unwrap();
    let rows = "deposit,4711,818181,929.2929\nwithdrawal,4711,818182,636363\nsecret,1,2,3\n";
    std::io::Write::write_all(&mut stream, format!("{HEADER}{rows}").as_bytes()).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answers = String::new();
    stream.read_to_string(&mut answers).unwrap();
    assert_eq!(answers, "1,ok\n2,R003\n3,R001\n");

    let stop = Command::new("kill").arg(program.id().to_string()).status();
    assert!(stop.unwrap().success());
    let output = program.wait_with_output().unwrap();
    assert!(output.status.success());
    let expected = accounts("4711,929.2929,0.0000,929.2929,false\n");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    // Nothing a sender wrote may end up here.
    let mut rest = String::new();
    errors.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "1 connections finished, 0 failed\n");
}
