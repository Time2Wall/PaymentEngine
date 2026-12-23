//! Real use, played with the real program: several servers, each with its own
//! database, and many clients who each send a story with a known ending.
//!
//! The expected answers and balances are written down here, without the engine.
//! More clients give more load:
//!
//! `SCENARIO_CLIENTS=3000 cargo test --release -p server --test scenarios -- --nocapture --test-threads=1`

#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::print_stdout,
    reason = "tests should stop at the first surprise"
)]

mod common;

use std::{
    env, fs, io,
    net::Ipv4Addr,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpSocket, TcpStream},
    sync::watch,
    task::{JoinSet, block_in_place},
    time::{sleep, timeout},
};

use crate::common::{PROGRAM, Program};

const HEADER: &str = "type,client,tx,amount\n";
const SERVERS: usize = 3;
/// Small payments and settled disputes in the middle of every story.
const ROUNDS: u32 = 50;
/// Long enough for a whole scenario, short enough to notice a hang.
const PATIENCE: Duration = Duration::from_mins(1);

/// One client: its rows, each with the answer it must get, and its final account.
struct Client {
    id: u16,
    rows: Vec<(String, &'static str)>,
    account: String,
}

impl Client {
    fn new(id: u16) -> Self {
        let first = u32::from(id) * 1_000;
        let row =
            |kind: &str, tx: u32, amount: &str| format!("{kind},{id},{},{amount}\n", first + tx);
        let mut rounds = Vec::new();
        for tx in (100..).step_by(2).take(ROUNDS as usize) {
            rounds.push((row("deposit", tx, "0.0003"), "ok"));
            rounds.push((row("withdrawal", tx + 1, "0.0001"), "ok"));
            rounds.push((row("dispute", tx, ""), "ok"));
            rounds.push((row("resolve", tx, ""), "ok"));
        }
        // Balances are in ten-thousandths.
        let (before, after, available, held, locked) = match id % 4 {
            // An ordinary client.
            0 => (
                vec![(row("deposit", 1, "100.5"), "ok")],
                vec![(row("withdrawal", 2, "40.25"), "ok")],
                602_500,
                0,
                false,
            ),
            // A dispute that is settled and then opened again.
            1 => (
                vec![
                    (row("deposit", 1, "50"), "ok"),
                    (row("dispute", 1, ""), "ok"),
                ],
                vec![(row("resolve", 1, ""), "ok"), (row("dispute", 1, ""), "ok")],
                0,
                500_000,
                false,
            ),
            // Fraud: the deposit is charged back after part of it was spent.
            2 => (
                vec![(row("deposit", 1, "80"), "ok")],
                vec![
                    (row("withdrawal", 2, "30"), "ok"),
                    (row("dispute", 1, ""), "ok"),
                    (row("chargeback", 1, ""), "ok"),
                    (row("deposit", 3, "5"), "R004"),
                ],
                -300_000,
                0,
                true,
            ),
            // A client whose software makes every mistake.
            _ => (
                vec![(row("deposit", 1, "10"), "ok")],
                vec![
                    (row("refund", 2, "1"), "R001"),
                    (row("deposit", 3, "-1"), "R002"),
                    (row("withdrawal", 4, "1000"), "R003"),
                    (row("deposit", 1, "10"), "R005"),
                    (row("dispute", 9, ""), "R006"),
                    (row("resolve", 1, ""), "R007"),
                ],
                100_000,
                0,
                false,
            ),
        };
        let available = available + i64::from(ROUNDS) * 2;
        let (available, held, total) = (money(available), money(held), money(available + held));
        Self {
            id,
            rows: [before, rounds, after].concat(),
            account: format!("{id},{available},{held},{total},{locked}\n"),
        }
    }
}

fn money(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let value = value.abs();
    format!("{sign}{}.{:04}", value / 10_000, value % 10_000)
}

fn clients() -> Vec<Arc<Client>> {
    let count = env::var("SCENARIO_CLIENTS").map_or(90, |count| count.parse().unwrap());
    (1..=count).map(|id| Arc::new(Client::new(id))).collect()
}

fn accounts<'a>(clients: impl IntoIterator<Item = &'a Arc<Client>>) -> String {
    let rows: String = clients.into_iter().map(|it| it.account.as_str()).collect();
    format!("client,available,held,total,locked\n{rows}")
}

/// What one client went through.
#[derive(Default)]
struct Played {
    /// Connections that the server lost.
    interrupted: usize,
    /// Rows sent again that turned out to be applied already.
    repeated: usize,
    slowest: Duration,
}

/// One server through its restarts, with the clients that always use it.
struct Site {
    server: Program,
    database: PathBuf,
    address: watch::Sender<String>,
    clients: Vec<Arc<Client>>,
    answered: Arc<AtomicUsize>,
    senders: JoinSet<Played>,
    opened: Instant,
}

impl Site {
    fn open(database: PathBuf, clients: Vec<Arc<Client>>) -> Self {
        let server = Program::start(&database);
        let (address, addresses) = watch::channel(server.address.clone());
        let answered = Arc::default();
        let mut senders = JoinSet::new();
        for client in &clients {
            senders.spawn(play(
                Arc::clone(client),
                addresses.clone(),
                Arc::clone(&answered),
            ));
        }
        Self {
            server,
            database,
            address,
            clients,
            answered,
            senders,
            opened: Instant::now(),
        }
    }

    /// Waits until this many of every hundred rows are answered.
    async fn reached(&self, percent: usize) {
        let rows: usize = self.clients.iter().map(|it| it.rows.len()).sum();
        let start = Instant::now();
        while self.answered.load(Ordering::Relaxed) * 100 < rows * percent {
            assert!(start.elapsed() < PATIENCE, "a client has failed or hangs");
            sleep(Duration::from_millis(1)).await;
        }
    }

    /// Ends the server with a signal, starts it again and tells the clients where.
    fn restart(&mut self, signal: &str) {
        let id = self.server.process.id().to_string();
        let kill = Command::new("kill").args([signal, &id]).status();
        assert!(kill.unwrap().success());
        // Clients on this thread must go on, or the server waits for them.
        block_in_place(|| self.server.process.wait()).unwrap();
        self.server = Program::start(&self.database);
        self.address.send_replace(self.server.address.clone());
    }

    /// Waits for all clients, stops the server and checks every account. Returns
    /// how often a client was interrupted, and what the server wrote.
    async fn close(mut self, scenario: &str) -> (usize, String, String) {
        let mut all = Played::default();
        while let Some(sender) = self.senders.join_next().await {
            let played = sender.unwrap();
            all.interrupted += played.interrupted;
            all.repeated += played.repeated;
            all.slowest = all.slowest.max(played.slowest);
        }
        let took = self.opened.elapsed();
        let (output, errors) = self.server.stop();
        assert_eq!(output, accounts(&self.clients));
        // Every row that had to be applied was applied once, and the records show it.
        let rows = self.clients.iter().flat_map(|client| &client.rows);
        let applied = rows.filter(|(_, expected)| *expected == "ok").count();
        let records = rusqlite::Connection::open(&self.database).unwrap();
        let count = "SELECT count(*) FROM answers WHERE answer = 'ok'";
        let recorded: i64 = records.query_row(count, (), |row| row.get(0)).unwrap();
        assert_eq!(usize::try_from(recorded), Ok(applied));
        println!(
            "{scenario}: {} clients, {} rows in {took:.1?}, {} interruptions, {} repeated rows refused, \
             slowest answer {:.1?}, all answers and balances right",
            self.clients.len(),
            self.answered.load(Ordering::Relaxed),
            all.interrupted,
            all.repeated,
            all.slowest,
        );
        (all.interrupted, output, errors)
    }
}

/// Sends one client's rows, waiting for each answer. When the connection is lost,
/// continues on a new one from the first row without an answer.
async fn play(
    client: Arc<Client>,
    mut address: watch::Receiver<String>,
    answered: Arc<AtomicUsize>,
) -> Played {
    let mut played = Played::default();
    let (mut next, mut sent) = (0, None);
    'connection: loop {
        let server = address.borrow_and_update().clone();
        // The server limits each address, so clients come from different ones.
        if let Ok(stream) = connect(&server, client.id % 100).await {
            let mut stream = BufReader::new(stream);
            stream.write_all(HEADER.as_bytes()).await.ok();
            while let Some((row, expected)) = client.rows.get(next) {
                // Only a row that was sent before may turn out to be applied already.
                let again = sent.replace(next) == Some(next);
                // Now and then a client loses its network before it gets the answer.
                if !again && next % 7 == 3 && *expected == "ok" {
                    stream.write_all(row.as_bytes()).await.ok();
                    continue 'connection;
                }
                let start = Instant::now();
                let Some(answer) = ask(&mut stream, row).await else {
                    break;
                };
                played.slowest = played.slowest.max(start.elapsed());
                if answer != *expected {
                    let repeated = again && matches!(&*answer, "R005" | "R007");
                    assert!(
                        repeated && *expected == "ok",
                        "client {}: {row:?} got {answer}, not {expected}",
                        client.id
                    );
                    played.repeated += 1;
                }
                next += 1;
                answered.fetch_add(1, Ordering::Relaxed);
            }
            if next == client.rows.len() {
                return played;
            }
        }
        played.interrupted += 1;
        timeout(PATIENCE, address.changed()).await.unwrap().unwrap();
    }
}

/// Connects from the local address `127.0.0.1` or one of those after it. Only Linux
/// has them without any setup.
async fn connect(server: &str, host: u16) -> io::Result<TcpStream> {
    let socket = TcpSocket::new_v4()?;
    if cfg!(target_os = "linux") {
        let host = Ipv4Addr::from_bits(0x7F00_0001 + u32::from(host));
        socket.bind((host, 0).into())?;
    }
    socket.connect(server.parse().unwrap()).await
}

/// The code that answers a row, or nothing when the connection is lost.
async fn ask(stream: &mut BufReader<TcpStream>, row: &str) -> Option<String> {
    stream.write_all(row.as_bytes()).await.ok()?;
    let mut answer = String::new();
    let read = stream.read_line(&mut answer);
    timeout(PATIENCE, read).await.unwrap().ok()?;
    let (_, code) = answer.strip_suffix('\n')?.split_once(',')?;
    Some(code.to_owned())
}

/// Three servers, and every client always on the same one.
fn open_sites(folder: &TempDir, clients: &[Arc<Client>]) -> Vec<Site> {
    let site = |server| {
        let clients = clients.iter().skip(server).step_by(SERVERS);
        let database = folder.path().join(format!("{server}.db"));
        Site::open(database, clients.cloned().collect())
    };
    (0..SERVERS).map(site).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_business_day_on_three_servers() {
    let folder = TempDir::new().unwrap();
    let clients = clients();
    let sites = open_sites(&folder, &clients);

    // A second server may not use a database that is in use.
    sites[0].reached(20).await;
    let second = Command::new(PROGRAM)
        .arg("127.0.0.1:0")
        .arg(&sites[0].database)
        .output()
        .unwrap();
    assert_eq!((second.status.code(), &*second.stdout), (Some(1), &b""[..]));
    let errors = String::from_utf8(second.stderr).unwrap();
    assert!(errors.contains("E008"));
    common::log::check(&errors);

    // The second client's deposit is on the second server, so the first refuses its dispute.
    let answer = sites[0]
        .server
        .exchange(&format!("{HEADER}dispute,2,2001,\n"));
    assert_eq!(answer, "1,R006\n");

    for site in sites {
        assert_eq!(site.close("business day").await.0, 0);
    }

    // The command-line program gives the same accounts for all rows in one file.
    let mut file = HEADER.to_owned();
    let longest = clients.iter().map(|it| it.rows.len()).max().unwrap();
    for position in 0..longest {
        let rows = clients.iter().filter_map(|it| it.rows.get(position));
        file.extend(rows.map(|(row, _)| row.as_str()));
    }
    let transactions = folder.path().join("transactions.csv");
    fs::write(&transactions, file).unwrap();
    let program = Command::new(env!("CARGO"))
        .args(["run", "--quiet", "--locked", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
        .arg(transactions)
        .output()
        .unwrap();
    let errors = String::from_utf8(program.stderr).unwrap();
    assert!(program.status.success(), "{errors}");
    common::log::check(&errors);
    let output = String::from_utf8(program.stdout).unwrap();
    assert_eq!(output, accounts(&clients));
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_and_restarts_apply_every_payment_once() {
    let folder = TempDir::new().unwrap();
    let mut sites = open_sites(&folder, &clients());

    // A planned restart, at its own pace beside the crashes.
    let mut planned = sites.remove(1);
    let planned = tokio::spawn(async move {
        planned.reached(50).await;
        planned.restart("-TERM");
        planned
    });
    for percent in [25, 60] {
        sites[0].reached(percent).await;
        sites[0].restart("-KILL");
    }
    sites.push(planned.await.unwrap());

    let expected = [
        ("crashed twice", true),
        ("left alone", false),
        ("restarted once", true),
    ];
    for (site, (name, disturbed)) in sites.into_iter().zip(expected) {
        let database = site.database.clone();
        let (interrupted, output, _) = site.close(name).await;
        assert_eq!(interrupted > 0, disturbed, "{name}");
        assert_eq!(Program::start(&database).stop().0, output, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_senders_do_not_disturb_the_others() {
    let folder = TempDir::new().unwrap();
    let site = Site::open(folder.path().join("test.db"), clients());
    let address = site.server.address.clone();

    let long_line = [HEADER.as_bytes(), &vec![b'9'; 100_000]].concat();
    let binary = [HEADER.as_bytes(), b"\x00\xff\n;DROP TABLE applied\n"].concat();
    let mut answered = JoinSet::new();
    let mut silent = Vec::new();
    for _ in 0..10 {
        for (input, expected) in [
            (b"GET / HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(), "E003\n"),
            (long_line.clone(), "E005\n"),
            (binary.clone(), "1,R001\n2,R001\n"),
            // Cut off in the middle of its amount.
            (format!("{HEADER}deposit,65535,1,10").into(), "1,R001\n"),
        ] {
            let mut stream = TcpStream::connect(&address).await.unwrap();
            answered.spawn(async move {
                stream.write_all(&input).await.unwrap();
                stream.shutdown().await.unwrap();
                let mut answers = String::new();
                let read = stream.read_to_string(&mut answers);
                timeout(PATIENCE, read).await.unwrap().unwrap();
                assert_eq!(answers, expected);
            });
        }
        // One connects and says nothing, one never reads its answers.
        silent.push(TcpStream::connect(&address).await.unwrap());
        let mut flood = TcpStream::connect(&address).await.unwrap();
        flood.write_all(HEADER.as_bytes()).await.unwrap();
        let rows = "x\n".repeat(10_000);
        let write = async { while flood.write_all(rows.as_bytes()).await.is_ok() {} };
        timeout(Duration::from_millis(50), write).await.ok();
        silent.push(flood);
    }
    while let Some(sender) = answered.join_next().await {
        sender.unwrap();
    }
    site.reached(100).await;
    drop(silent);

    let (interrupted, _, errors) = site.close("beside hostile senders").await;
    assert_eq!(interrupted, 0);
    // Nothing that a sender wrote ends up here.
    assert_eq!(errors.lines().count(), 1, "{errors}");
    assert!(errors.contains(" connections finished, "), "{errors}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runaway_sender_does_not_slow_the_others() {
    let folder = TempDir::new().unwrap();
    let alone = Site::open(folder.path().join("alone.db"), clients());
    alone.close("without a runaway sender").await;

    let site = Site::open(folder.path().join("test.db"), clients());
    let answered = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    // One machine sends as fast as it can on many connections, and reads its answers.
    let mut runaway = JoinSet::new();
    for client in 0..clients().len().min(1_000) {
        let stream = connect(&site.server.address, 200).await.unwrap();
        let (input, mut output) = stream.into_split();
        let answered = Arc::clone(&answered);
        runaway.spawn(async move {
            let mut answers = BufReader::new(input).lines();
            while answers.next_line().await.is_ok_and(|line| line.is_some()) {
                answered.fetch_add(1, Ordering::Relaxed);
            }
        });
        runaway.spawn(async move {
            let rows = format!("dispute,{},1,\n", 60_000 + client).repeat(1_000);
            output.write_all(HEADER.as_bytes()).await.unwrap();
            while output.write_all(rows.as_bytes()).await.is_ok() {}
        });
    }
    site.reached(100).await;
    // The rate, and a second that is free at the start.
    let allowed = 20 * (start.elapsed().as_millis() + 1_000);
    let answered = answered.load(Ordering::Relaxed);
    println!("the runaway sender got {answered} answers");
    assert!(answered as u128 <= allowed, "{answered} of {allowed}");
    runaway.shutdown().await;
    site.close("beside a runaway sender").await;
}
