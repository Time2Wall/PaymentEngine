//! Runs the server on a free port and talks to it over real connections.

#![expect(
    clippy::unwrap_used,
    reason = "tests should stop at the first surprise"
)]

mod common;

use std::{
    ffi::OsStr,
    fmt::Write,
    fs,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use engine::Engine;
use server::{DatabaseError, Limits, Outcome};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::timeout,
};

use crate::common::{PROGRAM, Program};

const HEADER: &str = "type,client,tx,amount\n";

/// Long enough for any answer, short enough to notice a hang.
const PATIENCE: Duration = Duration::from_secs(10);

struct Server {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<Outcome, DatabaseError>>,
}

impl Server {
    async fn start(limits: Limits) -> Self {
        let folder = TempDir::new().unwrap();
        Self::start_with(folder.path().join("test.db"), limits, folder).await
    }

    /// Keeps `folder` until the server has stopped.
    async fn start_with(database: PathBuf, limits: Limits, folder: impl Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _folder = folder;
            let stop = async {
                stopped.await.ok();
            };
            server::run(listener, &database, limits, stop).await
        });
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
        let outcome = timeout(PATIENCE, self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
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
async fn many_senders_share_the_server_without_losing_a_cent() {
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
                let (client, tx) = (sender + 1, (sender * ROUNDS + round) * 2);
                writeln!(input, "deposit,{client},{tx},0.0003").unwrap();
                writeln!(input, "withdrawal,{client},{},0.0001", tx + 1).unwrap();
            }
            stream.write_all(input.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            let answers = read_to_end(&mut stream).await;
            assert_eq!(answers.matches(",ok\n").count(), 100, "{answers}");
        });
    }
    while let Some(sender) = senders.join_next().await {
        sender.unwrap();
    }

    let mut expected = accounts("");
    for client in 1..=SENDERS {
        writeln!(expected, "{client},0.0100,0.0000,0.0100,false").unwrap();
    }
    assert_eq!(server.stop().await, (expected, u64::from(SENDERS), 0));
}

#[tokio::test]
async fn mixed_transactions_give_the_same_accounts_as_one_engine() {
    const CLIENTS: u32 = 60;

    let server = Server::start(Limits::default()).await;
    let mut engine = Engine::default();
    let mut inputs = Vec::new();
    let mut random = 1_u32;
    for client in 1..=CLIENTS {
        let mut input = HEADER.to_owned();
        for row in 0..200 {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (kind, pick) = (random >> 28, (random >> 8) % 1_000);
            let tx = client * 1_000 + row;
            // Dispute steps name one of the last few rows, which may fit or not.
            let earlier = tx - pick % (row.min(5) + 1);
            let line = match kind {
                0..=5 => format!("deposit,{client},{tx},{pick}.25"),
                6..=7 => format!("withdrawal,{client},{tx},{pick}.5"),
                8..=11 => format!("dispute,{client},{earlier},"),
                12..=13 => format!("resolve,{client},{earlier},"),
                _ if pick < 700 => format!("chargeback,{client},{earlier},"),
                _ => format!("deposit,{client},{tx},-1"),
            };
            if let Ok(transaction) = wire::parse_row(line.split(',')) {
                engine.apply(transaction).ok();
            }
            writeln!(input, "{line}").unwrap();
        }
        inputs.push(input);
    }

    let mut senders = JoinSet::new();
    for input in inputs {
        let mut stream = server.connect().await;
        senders.spawn(async move {
            stream.write_all(input.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
            read_to_end(&mut stream).await.lines().count()
        });
    }
    assert!(
        senders
            .join_all()
            .await
            .iter()
            .all(|answers| *answers == 200)
    );
    let mut expected = Vec::new();
    wire::write_accounts(&mut expected, engine.accounts()).unwrap();
    let expected = String::from_utf8(expected).unwrap();
    assert!(expected.contains(",true\n") && expected.contains(",false\n"));
    assert_eq!(server.stop().await.0, expected);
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
async fn a_row_left_on_an_older_connection_is_refused() {
    let server = Server::start(Limits::default()).await;
    let mut old = server.connect().await;
    let input = format!("{HEADER}deposit,1,1,5\ndeposit,2,2,5\ndeposit,3,3,5\n");
    old.write_all(input.as_bytes()).await.unwrap();
    for row in 1..=3 {
        assert_eq!(read_line(&mut old).await, format!("{row},ok\n"));
    }

    // Each sender repeats a row that the old connection still has, and goes on.
    let repeated = "dispute,1,1,\nresolve,1,1,\nwithdrawal,2,4,9\ndeposit,2,5,9\n";
    let answers = server.exchange(&format!("{HEADER}{repeated}")).await;
    assert_eq!(answers, "1,ok\n2,ok\n3,R003\n4,ok\n");

    old.write_all(b"dispute,1,1,\nwithdrawal,2,4,9\ndeposit,2,6,1\ndeposit,3,7,1\n")
        .await
        .unwrap();
    old.shutdown().await.unwrap();
    // The last client has not moved to another connection.
    assert_eq!(
        read_to_end(&mut old).await,
        "4,R009\n5,R009\n6,R009\n7,ok\n"
    );
    let rows = "1,5.0000,0.0000,5.0000,false\n2,14.0000,0.0000,14.0000,false\n3,6.0000,0.0000,6.0000,false\n";
    assert_eq!(server.stop().await.0, accounts(rows));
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

    other.write_all(b"deposit,2,2,1\n").await.unwrap();
    assert_eq!(read_line(&mut other).await, "1,ok\n");
    drop(other);
    let expected = accounts("1,5.0000,0.0000,5.0000,false\n2,1.0000,0.0000,1.0000,false\n");
    assert_eq!(server.stop().await, (expected, 1, 2));
}

#[tokio::test]
async fn a_refused_sender_cannot_go_on_sending_but_still_gets_its_answer() {
    // More than the system holds for a receiver that does not read.
    const FLOOD: usize = 64 * 1024 * 1024;

    let limits = Limits {
        linger: PATIENCE,
        ..Limits::default()
    };
    let server = Server::start(limits).await;
    let mut stream = server.connect().await;
    stream.write_all(b"wrong,header\n").await.unwrap();
    let flood = vec![b'x'; FLOOD];
    let sent = timeout(Duration::from_secs(2), stream.write_all(&flood)).await;
    assert!(sent.is_err(), "the server read everything");
    assert_eq!(read_line(&mut stream).await, "E003\n");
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
        address_rate: u32::MAX,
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
async fn an_address_gets_only_its_share_of_the_connections() {
    let server = Server::start(Limits {
        connections_per_address: 2,
        ..Limits::default()
    })
    .await;
    let mut first = server.connect().await;
    let _second = server.connect().await;
    assert_eq!(read_to_end(&mut server.connect().await).await, "E009\n");

    // A place that becomes free can be used again.
    first.shutdown().await.unwrap();
    assert_eq!(read_to_end(&mut first).await, "");
    let input = format!("{HEADER}deposit,1,1,5\n");
    let answer = async {
        loop {
            let mut stream = server.connect().await;
            stream.write_all(input.as_bytes()).await.ok();
            stream.shutdown().await.ok();
            let mut answer = String::new();
            if stream.read_to_string(&mut answer).await.is_ok() && answer != "E009\n" {
                return answer;
            }
        }
    };
    assert_eq!(timeout(PATIENCE, answer).await.unwrap(), "1,ok\n");
}

#[tokio::test]
async fn an_address_may_connect_only_so_often() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let limits = Limits {
        connection_rate: 20,
        ..Limits::default()
    };
    let server = Server::start_with(database.clone(), limits, ()).await;
    let mut refused = 0;
    for _ in 0..200 {
        if knock(&server).await == "E009\n" {
            refused += 1;
        }
    }
    assert!(refused >= 100, "{refused}");
    // Trying too often does not lock anyone out.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = server.exchange(format!("{HEADER}deposit,1,1,5\n")).await;
    assert_eq!(answer, "1,ok\n");
    server.stop().await;

    // Whoever knocks too often cannot fill the disk with records.
    let connection = rusqlite::Connection::open(&database).unwrap();
    let count = "SELECT count(*) FROM events WHERE event = 'refused'";
    let recorded: i64 = connection.query_row(count, (), |row| row.get(0)).unwrap();
    assert_eq!(recorded, 0);
}

/// Connects, sends nothing and returns what the server says.
async fn knock(server: &Server) -> String {
    let mut stream = server.connect().await;
    stream.shutdown().await.unwrap();
    read_to_end(&mut stream).await
}

#[tokio::test]
async fn an_older_connection_does_not_use_up_the_rate_of_the_newer_one() {
    let server = Server::start(Limits {
        client_rate: 100,
        ..Limits::default()
    })
    .await;
    let mut old = server.connect().await;
    let mut new = server.connect().await;
    let first = format!("{HEADER}deposit,1,1,1\n");
    new.write_all(first.as_bytes()).await.unwrap();
    assert_eq!(read_line(&mut new).await, "1,ok\n");
    let flood = format!("{HEADER}{}", "dispute,1,1,\n".repeat(1_000));
    old.write_all(flood.as_bytes()).await.unwrap();
    old.shutdown().await.unwrap();
    let answers = read_to_end(&mut old).await;
    assert_eq!(answers.matches(",R009\n").count(), 1_000);
    let start = Instant::now();
    new.write_all(b"deposit,1,2,1\n").await.unwrap();
    assert_eq!(read_line(&mut new).await, "2,ok\n");
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_client_above_its_rate_waits_and_loses_nothing() {
    let server = Server::start(Limits {
        client_rate: 100,
        ..Limits::default()
    })
    .await;
    let mut input = HEADER.to_owned();
    for tx in 0..150 {
        writeln!(input, "deposit,1,{tx},1").unwrap();
    }
    let start = Instant::now();
    let fast = server.exchange(&input);
    let other = async {
        let answer = server.exchange(format!("{HEADER}deposit,2,900,1\n")).await;
        (answer, start.elapsed())
    };
    let (answers, (answer, waited)) = tokio::join!(fast, other);
    // A second's worth is free, and the other fifty take half a second.
    assert!(start.elapsed() >= Duration::from_millis(450));
    assert_eq!(answers.matches(",ok\n").count(), 150);
    assert_eq!(answer, "1,ok\n");
    assert!(waited < Duration::from_millis(400), "{waited:?}");
}

#[tokio::test]
async fn all_lines_from_one_address_share_a_rate() {
    let server = Server::start(Limits {
        address_rate: 100,
        ..Limits::default()
    })
    .await;
    // Empty and unreadable lines cost the server time too.
    let start = Instant::now();
    let empty = server.exchange("\n".repeat(75));
    let unreadable = server.exchange(format!("{HEADER}{}", "x\n".repeat(74)));
    let (_, answers) = tokio::join!(empty, unreadable);
    assert!(start.elapsed() >= Duration::from_millis(450));
    assert_eq!(answers.matches(",R001\n").count(), 74);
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

#[tokio::test]
async fn a_restart_continues_where_the_server_stopped() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let first = format!(
        "{HEADER}deposit, 1 ,1, 5.50000\nwithdrawal,1,2,2\nwithdrawal,1,3,9\ndeposit,2,4,7\ndispute,2,4\n"
    );
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    let answers = server.exchange(&first).await;
    assert_eq!(answers, "1,ok\n2,ok\n3,R003\n4,ok\n5,ok\n");
    let before = server.stop().await.0;

    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    let answers = server.exchange(&first).await;
    assert_eq!(answers, "1,R005\n2,R005\n3,R003\n4,R005\n5,R007\n");
    assert_eq!(server.stop().await.0, before);

    let server = Server::start_with(database, Limits::default(), ()).await;
    let rest = format!("{HEADER}chargeback,2,4\ndeposit,1,5,1\n");
    assert_eq!(server.exchange(rest).await, "1,ok\n2,ok\n");
    let expected = accounts("1,4.5000,0.0000,4.5000,false\n2,0.0000,0.0000,0.0000,true\n");
    assert_eq!(server.stop().await.0, expected);
}

#[tokio::test]
async fn a_row_that_cannot_be_stored_is_never_confirmed() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    server.stop().await;
    let refuse_client_2 = "CREATE TRIGGER full BEFORE INSERT ON answers WHEN new.client = 2
        BEGIN SELECT raise(ABORT, 'full'); END";
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute_batch(refuse_client_2).unwrap();
    drop(connection);

    let server = Server::start_with(database, Limits::default(), ()).await;
    let mut stream = server.connect().await;
    let input = format!("{HEADER}deposit,1,1,1\n");
    stream.write_all(input.as_bytes()).await.unwrap();
    assert_eq!(read_line(&mut stream).await, "1,ok\n");
    stream.write_all(b"deposit,2,2,1\n").await.unwrap();
    assert_eq!(read_to_end(&mut stream).await, "");
    // The server stops by itself, without accounts that are not on disk.
    let outcome = timeout(PATIENCE, server.task).await.unwrap().unwrap();
    let error = outcome.err().unwrap().to_string();
    assert_eq!(error, "Error code 1811: constraint failed");
}

#[tokio::test]
async fn every_answer_and_every_connection_leaves_a_record_that_stays() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let limits = Limits {
        connections_per_address: 1,
        ..Limits::default()
    };
    let server = Server::start_with(database.clone(), limits, ()).await;
    let mut open = server.connect().await;
    let rows = "deposit, 7 ,1, 5.50\nwithdrawal,7,2,9\nsecret,7,3,4\ndispute,7,1,secret\n";
    let input = format!("{HEADER}{rows}");
    open.write_all(input.as_bytes()).await.unwrap();
    for answer in ["1,ok\n", "2,R003\n", "3,R001\n", "4,ok\n"] {
        assert_eq!(read_line(&mut open).await, answer);
    }
    assert_eq!(read_to_end(&mut server.connect().await).await, "E009\n");
    drop(open);
    server.stop().await;
    let server = Server::start_with(database.clone(), limits, ()).await;
    assert_eq!(server.exchange("wrong header\n").await, "E003\n");
    server.stop().await;

    let connection = rusqlite::Connection::open(database).unwrap();
    let read = |columns: &str| {
        let query = format!("SELECT concat_ws(' ', {columns} ORDER BY position");
        let mut query = connection.prepare(&query).unwrap();
        let rows = query.query_map((), |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    assert_eq!(
        read("connection, answer, type, client, tx, amount) FROM answers"),
        [
            "1 ok deposit 7 1 5.50",
            "1 R003 withdrawal 7 2 9",
            // It is not a transaction, so its text could be anything.
            "1 R001",
            "1 ok dispute 7 1",
        ]
    );
    assert_eq!(
        read("event, connection, address) FROM events"),
        [
            "started",
            "opened 1 127.0.0.1",
            "refused 127.0.0.1",
            "finished 1",
            "stopped",
            "started",
            "opened 2 127.0.0.1",
            "failed: invalid data 2",
            "stopped",
        ]
    );
    let recent = "SELECT count(*) FROM events WHERE abs(at / 1000 - unixepoch()) > 60";
    let wrong: i64 = connection.query_row(recent, (), |row| row.get(0)).unwrap();
    assert_eq!(wrong, 0);
    for change in [
        "UPDATE answers SET client = 8",
        "DELETE FROM answers",
        "UPDATE events SET address = NULL",
        "DELETE FROM events",
    ] {
        let error = connection.execute(change, ()).unwrap_err().to_string();
        assert_eq!(error, "records stay as they are", "{change}");
    }
}

#[tokio::test]
async fn a_database_in_use_or_of_another_kind_is_refused() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    server.exchange(format!("{HEADER}deposit,1,1,5\n")).await;
    let second = Server::start_with(database.clone(), Limits::default(), ()).await;
    let outcome = timeout(PATIENCE, second.task).await.unwrap().unwrap();
    let error = outcome.err().unwrap().to_string();
    assert_eq!(error, "Error code 5: database is locked");
    server.stop().await;

    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("DROP TRIGGER answers_no_update; UPDATE answers SET amount = 'x'")
        .unwrap();
    drop(connection);
    // An earlier version kept its payments in another table.
    let earlier = folder.path().join("earlier.db");
    let connection = rusqlite::Connection::open(&earlier).unwrap();
    let table = "CREATE TABLE applied (position INTEGER PRIMARY KEY)";
    connection.execute_batch(table).unwrap();
    drop(connection);
    for database in [database, earlier.clone()] {
        let third = Server::start_with(database, Limits::default(), ()).await;
        let outcome = timeout(PATIENCE, third.task).await.unwrap().unwrap();
        let error = outcome.err().unwrap().to_string();
        assert_eq!(error, "it holds something this program did not write");
    }
    // A refused database belongs to someone else, so it is left as it was.
    let connection = rusqlite::Connection::open(&earlier).unwrap();
    let mode: String = connection
        .query_row("PRAGMA journal_mode", (), |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
}

#[tokio::test]
async fn a_database_with_a_table_of_sqlite_itself_still_starts() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    server.exchange(format!("{HEADER}deposit,1,1,5\n")).await;
    server.stop().await;

    // Someone who audits the records may run this. It adds the table `sqlite_stat1`.
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute_batch("ANALYZE").unwrap();
    drop(connection);
    let server = Server::start_with(database, Limits::default(), folder).await;
    let (accounts_after, ..) = server.stop().await;
    assert_eq!(accounts_after, accounts("1,5.0000,0.0000,5.0000,false\n"));
}

#[tokio::test]
async fn a_database_of_another_program_is_refused_even_if_it_looks_alike() {
    let folder = TempDir::new().unwrap();
    for (name, content) in [
        ("same table name", "CREATE TABLE answers (question TEXT)"),
        ("no tables yet", "PRAGMA application_id = 7"),
    ] {
        let database = folder.path().join(name);
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute_batch(content).unwrap();
        drop(connection);
        let before = fs::read(&database).unwrap();

        let server = Server::start_with(database.clone(), Limits::default(), ()).await;
        let outcome = timeout(PATIENCE, server.task).await.unwrap().unwrap();
        let error = outcome.err().unwrap().to_string();
        assert_eq!(error, "it holds something this program did not write");
        assert!(fs::read(&database).unwrap() == before, "{name}");
    }
}

#[tokio::test]
async fn a_database_from_before_the_mark_still_starts_and_gets_it() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    server.exchange(format!("{HEADER}deposit,1,1,5\n")).await;
    server.stop().await;

    let mark = || -> i32 {
        let connection = rusqlite::Connection::open(&database).unwrap();
        let mark = connection.query_row("PRAGMA application_id", (), |row| row.get(0));
        mark.unwrap()
    };
    let new = mark();
    assert_ne!(new, 0);
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch("PRAGMA application_id = 0")
        .unwrap();
    drop(connection);
    let server = Server::start_with(database.clone(), Limits::default(), ()).await;
    let (accounts_after, ..) = server.stop().await;
    assert_eq!(accounts_after, accounts("1,5.0000,0.0000,5.0000,false\n"));
    assert_eq!(mark(), new);
}

#[cfg(unix)]
#[tokio::test]
async fn every_database_name_is_a_file_that_only_its_user_can_read() {
    use std::os::unix::fs::PermissionsExt;

    let folder = TempDir::new().unwrap();
    for name in [":memory:", "file:x?mode=memory"] {
        // Relative names, as a user would type them.
        let mut command = Command::new(PROGRAM);
        let program = Program::spawn(command.current_dir(folder.path()), Path::new(name));
        // The amount of a dispute has no meaning, so it is not stored.
        program.exchange(&format!("{HEADER}deposit,1,1,5\ndispute,1,1,{name}\n"));
        program.stop();

        let file = folder.path().join(name);
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
        assert!(
            !fs::read(&file)
                .unwrap()
                .windows(name.len())
                .any(|part| part == name.as_bytes())
        );
        let mut command = Command::new(PROGRAM);
        let program = Program::spawn(command.current_dir(folder.path()), Path::new(name));
        assert_eq!(program.stop().0, accounts("1,0.0000,5.0000,5.0000,false\n"));
    }
}

#[cfg(unix)]
#[test]
fn log_holds_only_counts_and_accounts_go_to_the_output() {
    let folder = TempDir::new().unwrap();
    let program = Program::start(&folder.path().join("test.db"));
    let rows = "deposit,4711,818181,929.2929\nwithdrawal,4711,818182,636363\nsecret,1,2,3\n";
    let answers = program.exchange(&format!("{HEADER}{rows}"));
    assert_eq!(answers, "1,ok\n2,R003\n3,R001\n");

    let (output, errors) = program.stop();
    assert_eq!(output, accounts("4711,929.2929,0.0000,929.2929,false\n"));
    // Nothing a sender wrote may end up here.
    assert_eq!(errors, "1 connections finished, 0 failed\n");
}

#[cfg(unix)]
#[test]
fn a_crash_loses_nothing_that_was_confirmed() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let mut program = Program::start(&database);

    // Each sender deposits 1 per row until the program is gone.
    let (answered, first_answers) = std::sync::mpsc::channel();
    let senders: Vec<_> = (1..=8_u32)
        .map(|client| {
            let mut stream = std::net::TcpStream::connect(&program.address).unwrap();
            let mut input = stream.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut rows = HEADER.to_owned();
                for tx in 0..100_000 {
                    writeln!(rows, "deposit,{client},{},1", client * 1_000_000 + tx).unwrap();
                }
                std::io::Write::write_all(&mut input, rows.as_bytes()).ok();
            });
            let answered = answered.clone();
            std::thread::spawn(move || {
                let mut answers = vec![0];
                stream.read_exact(&mut answers).unwrap();
                answered.send(()).unwrap();
                stream.read_to_end(&mut answers).ok();
                String::from_utf8(answers).unwrap().matches(",ok\n").count()
            })
        })
        .collect();
    for _ in &senders {
        first_answers.recv_timeout(PATIENCE).unwrap();
    }
    program.process.kill().unwrap();
    program.process.wait().unwrap();
    let confirmed: Vec<usize> = senders.into_iter().map(|it| it.join().unwrap()).collect();
    assert!(confirmed.iter().all(|count| *count > 0), "{confirmed:?}");

    let (output, _) = Program::start(&database).stop();
    for (client, confirmed) in (1..).zip(confirmed) {
        let prefix = format!("{client},");
        let stored = output.lines().find_map(|line| {
            let available = line.strip_prefix(&prefix)?.split('.').next()?;
            available.parse::<usize>().ok()
        });
        assert!(stored.unwrap_or(0) >= confirmed, "client {client}");
    }
}

#[test]
fn a_failed_start_says_why() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().unwrap().to_string();
    let missing = folder.path().join("missing/test.db");
    let run = |arguments: &[&OsStr]| {
        let output = Command::new(PROGRAM).args(arguments).output().unwrap();
        assert_eq!(output.stdout, b"");
        let errors = String::from_utf8(output.stderr).unwrap();
        common::log::check(&errors);
        let last = errors.lines().last().unwrap().to_owned();
        (last, output.status.code().unwrap())
    };

    let (error, status) = run(&["secret".as_ref()]);
    assert!(
        error.starts_with("E001: ") && !error.contains("secret"),
        "{error}"
    );
    assert_eq!(status, 2);
    let (error, status) = run(&["127.0.0.1:0".as_ref(), database.as_ref(), "more".as_ref()]);
    assert!(error.starts_with("E001: "), "{error}");
    assert_eq!(status, 2);
    let (error, status) = run(&[taken.as_ref(), database.as_ref()]);
    assert!(error.starts_with("E006: "), "{error}");
    assert_eq!(status, 1);
    let (error, status) = run(&["127.0.0.1:0".as_ref(), missing.as_ref()]);
    assert!(
        error.starts_with("E008: ") && !error.contains("missing"),
        "{error}"
    );
    assert_eq!(status, 1);
    let other = folder.path().join("other.db");
    let connection = rusqlite::Connection::open(&other).unwrap();
    connection
        .execute_batch("CREATE TABLE other (id INTEGER)")
        .unwrap();
    drop(connection);
    let (error, status) = run(&["127.0.0.1:0".as_ref(), other.as_ref()]);
    assert!(
        error.starts_with("E008: ") && !error.contains("other"),
        "{error}"
    );
    assert_eq!(status, 1);
}

/// Makes saving one row take as long as counting this far.
fn slow_down(database: &Path, count: u32) {
    let slow = format!(
        "CREATE VIEW numbers AS WITH RECURSIVE number(n) AS
            (SELECT 1 UNION ALL SELECT n + 1 FROM number WHERE n < {count})
            SELECT n FROM number;
        CREATE TRIGGER slow AFTER INSERT ON answers
            BEGIN SELECT count(*) FROM numbers; END"
    );
    let connection = rusqlite::Connection::open(database).unwrap();
    connection.execute_batch(&slow).unwrap();
}

#[tokio::test]
async fn a_disk_that_is_only_slow_does_not_stop_the_server() {
    let limits = Limits {
        disk: Duration::from_secs(1),
        shutdown: Duration::from_millis(100),
        ..Limits::default()
    };
    for stopping in [false, true] {
        let folder = TempDir::new().unwrap();
        let database = folder.path().join("test.db");
        Server::start_with(database.clone(), Limits::default(), ())
            .await
            .stop()
            .await;
        slow_down(&database, 1_000_000);

        let server = Server::start_with(database, limits, folder).await;
        let mut input = HEADER.to_owned();
        for tx in 1..=40 {
            writeln!(input, "deposit,1,{tx},1").unwrap();
        }
        let since = Instant::now();
        if stopping {
            let mut sender = server.connect().await;
            sender.write_all(input.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
        } else {
            let answers = server.exchange(input).await;
            assert_eq!(answers.matches(",ok\n").count(), 40, "{answers}");
        }
        let expected = accounts("1,40.0000,0.0000,40.0000,false\n");
        assert_eq!(server.stop().await.0, expected, "{stopping}");
        assert!(since.elapsed() > limits.disk * 2, "{:?}", since.elapsed());
    }
}

#[tokio::test]
async fn a_disk_that_takes_too_long_stops_the_server() {
    let limits = Limits {
        disk: Duration::from_millis(400),
        shutdown: Duration::from_millis(100),
        ..Limits::default()
    };
    for stopping in [false, true] {
        let folder = TempDir::new().unwrap();
        let database = folder.path().join("test.db");
        Server::start_with(database.clone(), Limits::default(), ())
            .await
            .stop()
            .await;
        slow_down(&database, 20_000_000);

        let server = Server::start_with(database, limits, folder).await;
        let mut sender = server.connect().await;
        let row = format!("{HEADER}deposit,1,1,5\n");
        sender.write_all(row.as_bytes()).await.unwrap();
        if stopping {
            tokio::time::sleep(Duration::from_millis(100)).await;
            server.stop.send(()).unwrap();
        }
        let outcome = timeout(PATIENCE, server.task).await.unwrap().unwrap();
        let error = outcome.err().unwrap().to_string();
        assert_eq!(error, "the disk does not answer", "{stopping}");
        // Not confirmed, because it was not saved.
        assert_eq!(read_to_end(&mut sender).await, "");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_disk_that_does_not_answer_at_the_start_stops_the_server() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    // Opening a pipe for writing waits until someone reads from it.
    let made = Command::new("mkfifo").arg(&database).status().unwrap();
    assert!(made.success());
    let limits = Limits {
        disk: Duration::from_millis(100),
        ..Limits::default()
    };
    let server = Server::start_with(database.clone(), limits, ()).await;
    let outcome = timeout(PATIENCE, server.task).await.unwrap().unwrap();
    // Lets the waiting thread go, or the test would wait for it.
    let _reader = fs::File::open(&database).unwrap();
    let error = outcome.err().unwrap().to_string();
    assert_eq!(error, "the disk does not answer");
}

#[cfg(unix)]
#[test]
fn a_second_signal_ends_a_server_that_is_stuck() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    let mut program = Program::start(&database);
    let mut input = HEADER.to_owned();
    for client in 1..=5_000 {
        writeln!(input, "deposit,{client},{client},1").unwrap();
    }
    program.exchange(&input);

    let id = program.process.id().to_string();
    let signal = || assert!(Command::new("kill").arg(&id).status().unwrap().success());
    signal();
    // The accounts are more than a pipe holds, and nobody reads them.
    std::thread::sleep(Duration::from_millis(500));
    assert!(program.process.try_wait().unwrap().is_none());
    signal();
    let since = Instant::now();
    let status = loop {
        if let Some(status) = program.process.try_wait().unwrap() {
            break status;
        }
        assert!(since.elapsed() < PATIENCE, "still running");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(1));

    let (output, _) = Program::start(&database).stop();
    // One line for each client, and the header.
    assert_eq!(output.lines().count(), 5_001);
}

#[cfg(target_os = "linux")]
#[test]
fn accounts_that_cannot_be_printed_are_e004_and_stay_in_the_database() {
    let folder = TempDir::new().unwrap();
    let database = folder.path().join("test.db");
    // Every write to this device fails, as on a full disk.
    let mut shell = Command::new("sh");
    shell.args(["-c", "exec \"$0\" \"$@\" >/dev/full", PROGRAM]);
    let mut program = Program::spawn(&mut shell, &database);
    program.exchange(&format!("{HEADER}deposit,1,1,5\n"));
    let id = program.process.id().to_string();
    assert!(Command::new("kill").arg(id).status().unwrap().success());
    assert_eq!(program.process.wait().unwrap().code(), Some(1));
    let mut errors = String::new();
    program.errors.read_to_string(&mut errors).unwrap();
    common::log::check(&errors);
    assert!(
        errors.lines().last().unwrap().starts_with("E004: "),
        "{errors}"
    );

    let (output, _) = Program::start(&database).stop();
    assert_eq!(output, accounts("1,5.0000,0.0000,5.0000,false\n"));
}

#[cfg(target_os = "linux")]
#[test]
fn too_few_open_files_make_senders_wait_and_are_reported_once() {
    let folder = TempDir::new().unwrap();
    let mut shell = Command::new("sh");
    shell.args(["-c", "ulimit -n 30; exec \"$0\" \"$@\"", PROGRAM]);
    let program = Program::spawn(&mut shell, &folder.path().join("test.db"));

    let mut streams = Vec::new();
    let mut expected = accounts("");
    for client in 1..=60 {
        let mut stream = std::net::TcpStream::connect(&program.address).unwrap();
        let input = format!("{HEADER}deposit,{client},{client},1\n");
        writeln!(expected, "{client},1.0000,0.0000,1.0000,false").unwrap();
        std::io::Write::write_all(&mut stream, input.as_bytes()).unwrap();
        streams.push(stream);
    }
    // Leave time to run out of files before the first senders finish.
    std::thread::sleep(Duration::from_millis(300));
    for mut stream in streams {
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert_eq!(answer, "1,ok\n");
    }
    let (output, errors) = program.stop();
    assert_eq!(output, expected);
    assert_eq!(errors.matches("E007: ").count(), 1, "{errors}");
}
