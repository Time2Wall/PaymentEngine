# Server

Takes transactions over TCP from many connections at once. It saves every payment before it confirms it, and when it stops, it prints the accounts like the main program does.

```sh
cargo run --release -p server -- 127.0.0.1:7878 payments.db > accounts.csv
```

Both arguments are optional, and these are their defaults. The first build takes longer, because it compiles SQLite and needs a C compiler. Ctrl-C or SIGTERM stops it: it accepts no one new, lets each connection finish its current row, gives it a few seconds to receive its answers (see [Limits](#limits)), and then prints all accounts. The next start continues with them. A second Ctrl-C or SIGTERM ends it at once with the exit code 1, even in the middle of printing. That is as safe as a crash: every payment it had confirmed is still there.

## Protocol

A sender opens a connection, sends the same CSV as in a file (UTF-8 without a byte-order mark, lines ending in LF or CRLF, no quotes around fields, types and column names in lower case), starting with the header, and ends its input when it is done. The server answers every row in order with its number and the result:

```text
type,client,tx,amount
deposit,1,1,5            1,ok
withdrawal,1,2,9         2,R003
```

The R codes are the ones in the [main README](../../README.md#errors), and `R009`, which only the server uses. Blank lines are not counted. Three codes end the connection: `E003` for a wrong header, `E005` for a line that is too long, and `E009` when your address has too many connections or opens them too quickly. Then wait a moment and try again. Places held by connections that broke without a word become free after a minute.

What a sender needs to know:

- **Read the answers while sending.** A sender that never reads them is disconnected.
- **After a lost connection**, open a new one and continue from the first row without an answer. If that row had been applied, a deposit or withdrawal is answered with `R005` and changes nothing, even if the server was restarted in between. A repeated dispute step that had been applied is answered with `R007`, if you had waited for each answer.
- **Only a client's newest connection counts.** Once a newer connection has sent a row for a client, rows for that client that are still on their way on an older one are refused with `R009` and change nothing. So if you wait for each answer, a row you repeat never counts twice, and a repetition that was refused is not followed by a late first copy. If you get `R009`, a newer connection has sent for this client, even if it is closed by now. Open a new one to continue.
- **Send payments only after the first answer.** Newer means connected later. If a connection breaks before it has answered anything, the server may see it only after the next one. To rule that out, start with a row that changes nothing, such as `bad`, and wait for its answer `1,R001`.
- **Send again to the same server.** Another server has not seen the first attempt and would apply the row a second time.
- **Wait for each answer if the order matters.** A refused row is not remembered, so it can succeed when it is sent again. If later rows were already on their way, the balances can then differ from what the file order would give.
- **Send one client's rows over one connection at a time.** The others get `R009`. Many clients can share a connection, but a client above its rate slows down everyone on it, so give a very busy client its own.
- **End every row with a line break.** A last row without one is refused with `R001`, because it may have been cut off in the middle of an amount.

## Database

The database has two tables, and both only ever grow:

| Table | One record for | Holds |
|---|---|---|
| `answers` | every answered row, also a refused one | time, connection, type, client, tx, amount, and the answer |
| `events` | every start and stop of the server, and every connection that was opened, finished, failed or refused because its address had too many | time, event, connection, address |

The tables hold no balances: at the start, the server applies all rows with the answer `ok` again. Half a million rows take about half a second, and senders wait until it is done.

- **Saved means on disk.** Every commit waits for the disk (`synchronous = FULL`), so `ok` survives a power cut as well as a crash.
- **One commit serves many rows.** While the disk is busy, new rows wait and then share the next commit.
- **If saving fails, the server stops.** Rows it could not save are never confirmed, and it prints no accounts.
- **It contains payment data.** The server creates the file so that only its user can read it (on Unix). A file that already exists keeps its permissions. The accounts printed at the end are payment data too, and the file they are redirected to gets your shell's usual permissions.
- **There is one copy.** If the disk is lost, every payment since your last copy of the file is lost, and copying needs a short stop.
- **Copy it only after a clean stop.** While the server runs, and after a crash, the newest payments are in a second file whose name ends in `-wal`. After a crash, start and stop the server once before copying, or keep both files together.
- **It is marked as the server's.** The server sets SQLite's `application_id` and refuses a database with another mark or other tables, without changing it. A database from before there was a mark is recognised by its tables and gets the mark at the next start.
- **Refused rows change nothing at a start.** An account that never had an applied row, because its first withdrawal was refused, is not there after a restart.

## Audit

Every balance and every refusal can be explained from the records. This shows everything that happened to client 1, with the address it came from:

```sh
sqlite3 -header payments.db "
  SELECT datetime(a.at / 1000, 'unixepoch') AS time, type, tx, amount, answer, address
  FROM answers a
  JOIN events e ON e.connection = a.connection AND e.event = 'opened'
  WHERE client = 1 ORDER BY a.position"
```

Stop the server first, because it keeps the file to itself.

- **Every answer is recorded before it is sent**, in the same commit as the payment.
- **Records stay as they are.** The database refuses `UPDATE` and `DELETE`. That stops mistakes, but not a person who may write to the file. `INSERT OR REPLACE` still works, because checking for it made every payment about 12% slower.
- **Unreadable rows are recorded without their text.** It could contain anything. This is also why `R001` and `R002` have no client or id.
- **A connection without an end** was cut off when the server stopped. Except for the first, a start without a stop before it means that the server crashed or could not save.
- **Finding one client reads the whole table.** That takes about 0.1 seconds for a million rows. An index would answer faster, but every payment would have to wait for it.

## Errors

The server prints these on standard error, which never contains amounts, balances or ids.

| Code | Meaning |
|---|---|
| E001 | the address is not valid, or there are too many arguments |
| E004 | the accounts cannot be written |
| E006 | the server cannot start, for example because the port is in use |
| E007 | connections have to wait, usually for too few file descriptors |
| E008 | the database cannot be used, for example because the disk is full or another program has it open. If two servers start at the same moment, both can stop with this code; start one again |

After E001 the exit code is 2, and after E004, E006 or E008 it is 1. E007 does not stop the server.

## Limits

| Limit | Value | Why |
|---|---|---|
| Connections | 10,000 | More wait in the operating system's queue, as far as it allows (`net.core.somaxconn` on Linux). |
| Connections from one address | 1,000 | One machine must not take every place. More are refused with `E009`. |
| New connections from one address | 1,000 a second | Each one leaves two records. More are refused with `E009` and not recorded, so further attempts take no disk space. |
| Lines from one address | 20,000 a second | About a tenth of what the server can do on 4 cores. All connections of the address share it. |
| Rows for one client | 1,000 a second | Far more than one client's payments need. |
| Line | 1,024 bytes | Far more than a valid row needs. |
| Time for one line, or for reading answers | 60 seconds | Counts for the whole line, so sending it byte by byte does not extend it. |
| Time to read the last answers when the server closes a connection | 3 seconds | Closing at once could lose answers that are still on their way. |
| Time to finish when the server stops | 8 seconds | After that the remaining connections are closed. A slow disk can add to it, because the last payments are still saved. |
| Time for the disk to answer | 30 seconds | Without a limit, every sender would wait for a disk that never answers. This also holds at the start. Slow is not stuck: as long as rows are restored or saved, the time starts again. The server stops with `E008` and prints no accounts, so that a service manager can start it again. That is safe: rows it could not save were never confirmed. |

The rates for lines and rows refuse nothing. Whoever is faster gets a second's worth free, and then the server reads that connection more slowly. So no payment is lost and the order stays. Connecting again does not reset a rate. An IPv6 network of the usual size (/64) counts as one address.

Every connection needs a file descriptor. If the system allows fewer than you need, raise the limit first, for example with `ulimit -n 20000`. The server says so once, with `E007`, when connections have to wait for that reason.

## Is it ready?

`listening on` appears before the accounts are restored, so an open port does not mean that the server answers yet. To check, send the header and an unreadable row. The answer `1,R001` means that it is ready, and no account changes:

```sh
printf 'type,client,tx,amount\nbad\n' | nc -N 127.0.0.1 7878
```

## What it does not do

- **It does not know who is sending.** There is no login and no encryption, so anyone who can connect can send for any client, take over from the connection that did, or slow that client down. It listens on this machine only unless told otherwise.
- **It does not log single rows.** They are payment data, so they are only in the database.
- **It does not stop many machines together.** The limits hold for each address, so ten of them can still take all 10,000 places. Everyone behind one shared address also shares its limits.
- **It does not check that ids are unique.** Only a repeat of the same kind of row for the same client is sure to be noticed. The input guarantees unique ids.
- **It runs once per database.** A second server on the same file stops with `E008`, because each server keeps its balances in memory. To use several servers, give each its own database and always send a client to the same server.
- **It never forgets.** Its memory grows with every deposit and withdrawal, and its database and start time with every answered row. One address at its limits usually adds about 50 MB of records a minute, and up to about 150 MB if it tries to.

## Playing real use

`tests/scenarios.rs` starts several servers and plays many clients against them. `cargo test --workspace` runs it with 90 clients. This plays 3,000 and prints a line for each server:

```sh
ulimit -n 10000
SCENARIO_CLIENTS=3000 cargo test --release -p server --test scenarios -- --nocapture --test-threads=1
```

| Scenario | What has to be true at the end |
|---|---|
| A business day on three servers | Clients keep losing their connection before an answer arrives, also on dispute steps. Every answer and balance is right, and the command-line program gives the same accounts for all rows in one file. A second server on a used database is refused. |
| Crashes and restarts | One server is killed twice and one restarted. Clients continue where they were, every payment counts exactly once, and the third server notices nothing. |
| A runaway sender | One machine sends as fast as it can on up to 1,000 connections. It gets no more than its rate, and the others get their answers. |
| Hostile senders | Web requests, endless lines, binary data, cut-off rows, silence and floods change no balance and interrupt nobody. |

The test needs at least one open file per client, and each server one per client of its own.

This does not test a power cut or a failing disk, and all servers share one machine.

## Measuring

Start the server, then run the load example from a second terminal. The table in the main README used these three runs:

```sh
cargo run --release -p server --example load -- 127.0.0.1:7878 1000 1000
cargo run --release -p server --example load -- 127.0.0.1:7878 5000 200
cargo run --release -p server --example load -- 127.0.0.1:7878 10000 50
```

The arguments are the address, the number of connections and the rows on each. On Linux the example connects from 100 local addresses, because the server limits each one. Elsewhere it has one address and cannot open more than 1,000 connections. Raise `ulimit -n` in both terminals, and start the server with a new database file for every run, because it refuses ids it has seen. Every row deposits 1, so after stopping the server, the `total` of every client must equal the number of rows on each connection.
