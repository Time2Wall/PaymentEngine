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
    reason = "tests should stop at the first surprise"
)]

use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::watch,
    task::JoinSet,
    time::{sleep, timeout},
};

const HEADER: &str = "type,client,tx,amount\n";
const SERVERS: usize = 3;
/// Small payments in the middle of every story.
const ROUNDS: u32 = 100;
/// Long enough for a restart under load, short enough to notice a hang.
const PATIENCE: Duration = Duration::from_secs(30);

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

/// The program in a process of its own, on a free port.
struct Server {
    process: Child,
    address: String,
    errors: BufReader<ChildStderr>,
}

impl Server {
    fn start(database: &Path) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_payments-server"))
            .arg("127.0.0.1:0")
            .arg(database)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut errors = BufReader::new(process.stderr.take().unwrap());
        let mut started = String::new();
        errors.read_line(&mut started).unwrap();
        let address = started.trim().strip_prefix("listening on ").unwrap().into();
        Self {
            process,
            address,
            errors,
        }
    }

    /// Asks the program to stop. Returns its accounts and the rest of its messages.
    fn stop(mut self) -> (String, String) {
        let id = self.process.id().to_string();
        assert!(Command::new("kill").arg(id).status().unwrap().success());
        let (mut output, mut errors) = (String::new(), String::new());
        let stdout = self.process.stdout.as_mut().unwrap();
        stdout.read_to_string(&mut output).unwrap();
        self.errors.read_to_string(&mut errors).unwrap();
        assert!(self.process.wait().unwrap().success());
        (output, errors)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

/// One server through its restarts, with the clients that always use it.
struct Site {
    server: Server,
    database: PathBuf,
    address: watch::Sender<String>,
    clients: Vec<Arc<Client>>,
    answered: Arc<AtomicUsize>,
    senders: JoinSet<(usize, Duration)>,
}

impl Site {
    fn open(database: PathBuf, clients: Vec<Arc<Client>>) -> Self {
        let server = Server::start(&database);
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
        }
    }

    /// Waits until this many of every hundred rows are answered.
    async fn reached(&self, percent: usize) {
        let rows: usize = self.clients.iter().map(|it| it.rows.len()).sum();
        while self.answered.load(Ordering::Relaxed) * 100 < rows * percent {
            sleep(Duration::from_millis(1)).await;
        }
    }

    /// Starts the server again after it is gone, and tells the clients where.
    fn restart(&mut self) {
        self.server = Server::start(&self.database);
        self.address.send_replace(self.server.address.clone());
    }

    /// Waits for all clients, stops the server and checks every account. Returns
    /// how often a client was interrupted, and what the server wrote.
    async fn close(mut self, scenario: &str) -> (usize, String, String) {
        let (mut interrupted, mut slowest) = (0, Duration::ZERO);
        while let Some(sender) = self.senders.join_next().await {
            let (interruptions, wait) = sender.unwrap();
            interrupted += interruptions;
            slowest = slowest.max(wait);
        }
        let (output, errors) = self.server.stop();
        assert_eq!(output, accounts(&self.clients));
        println!(
            "{scenario}: {} clients, {} rows, {interrupted} interruptions, \
             slowest answer {slowest:.1?}, all answers and balances right",
            self.clients.len(),
            self.answered.load(Ordering::Relaxed),
        );
        (interrupted, output, errors)
    }
}

/// Sends one client's rows, waiting for each answer. When the connection is lost,
/// continues on a new one from the first row without an answer.
async fn play(
    client: Arc<Client>,
    mut address: watch::Receiver<String>,
    answered: Arc<AtomicUsize>,
) -> (usize, Duration) {
    let (mut interrupted, mut slowest) = (0, Duration::ZERO);
    let (mut next, mut sent) = (0, None);
    loop {
        let server = address.borrow_and_update().clone();
        if let Ok(stream) = TcpStream::connect(server).await {
            let mut stream = tokio::io::BufReader::new(stream);
            stream.write_all(HEADER.as_bytes()).await.ok();
            while let Some((row, expected)) = client.rows.get(next) {
                // Only a row that was sent before may turn out to be applied already.
                let repeated = sent == Some(next) && *expected == "ok";
                sent = Some(next);
                let start = Instant::now();
                let Some(answer) = ask(&mut stream, row).await else {
                    break;
                };
                slowest = slowest.max(start.elapsed());
                assert!(
                    answer == *expected || repeated && matches!(&*answer, "R005" | "R007"),
                    "client {}: {row:?} got {answer}, not {expected}",
                    client.id
                );
                next += 1;
                answered.fetch_add(1, Ordering::Relaxed);
            }
            if next == client.rows.len() {
                return (interrupted, slowest);
            }
        }
        interrupted += 1;
        timeout(PATIENCE, address.changed()).await.unwrap().unwrap();
    }
}

/// The code that answers a row, or nothing when the connection is lost.
async fn ask(stream: &mut tokio::io::BufReader<TcpStream>, row: &str) -> Option<String> {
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
    let second = Command::new(env!("CARGO_BIN_EXE_payments-server"))
        .arg("127.0.0.1:0")
        .arg(&sites[0].database)
        .output()
        .unwrap();
    assert_eq!((second.status.code(), &*second.stdout), (Some(1), &b""[..]));
    assert!(String::from_utf8(second.stderr).unwrap().contains("E008"));

    // The second client's deposit is on the second server, so the first refuses its dispute.
    let stream = TcpStream::connect(&sites[0].server.address).await.unwrap();
    let dispute = format!("{HEADER}dispute,2,2001,\n");
    let answer = ask(&mut tokio::io::BufReader::new(stream), &dispute).await;
    assert_eq!(answer.as_deref(), Some("R006"));

    let mut rows = Vec::new();
    for site in sites {
        let (interrupted, output, _) = site.close("business day").await;
        assert_eq!(interrupted, 0);
        rows.extend(output.lines().skip(1).map(|row| format!("{row}\n")));
    }
    rows.sort_by_key(|row| row.split(',').next().unwrap().parse::<u16>().unwrap());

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
    let output = String::from_utf8(program.stdout).unwrap();
    assert_eq!(output, accounts(&clients));
    assert_eq!(output.split_once('\n').unwrap().1, rows.concat());
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_and_restarts_apply_every_payment_once() {
    let folder = TempDir::new().unwrap();
    let mut sites = open_sites(&folder, &clients());

    for percent in [25, 60] {
        sites[0].reached(percent).await;
        sites[0].server.process.kill().unwrap();
        sites[0].server.process.wait().unwrap();
        sites[0].restart();
    }
    // A planned restart. The old server has to be gone before the new one starts.
    sites[1].reached(75).await;
    let id = sites[1].server.process.id().to_string();
    assert!(Command::new("kill").arg(id).status().unwrap().success());
    assert!(sites[1].server.process.wait().unwrap().success());
    sites[1].restart();

    let names = ["crashed twice", "restarted once", "left alone"];
    let disturbed = [true, true, false];
    for ((site, name), disturbed) in sites.into_iter().zip(names).zip(disturbed) {
        let database = site.database.clone();
        let (interrupted, output, _) = site.close(name).await;
        assert_eq!(interrupted > 0, disturbed, "{name}");
        assert_eq!(Server::start(&database).stop().0, output, "{name}");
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
