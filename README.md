# Payments engine

Reads a CSV file of transactions, applies them to client accounts in order, and prints the resulting balances as CSV.

```sh
cargo run -- transactions.csv > accounts.csv
```

It builds with Rust 1.85 or newer. Its tests need 1.87, and the optional server needs 1.91. To try the program on sample data, use a file from `tests/fixtures`:

```sh
cargo run -- tests/fixtures/disputes.csv
```

## How it is built

| Part | Job |
|---|---|
| `crates/engine` | The rules of money. A library with no input or output, so it can be tested and reused on its own. |
| `crates/wire` | The text form: turns one row into a `Transaction` or a reason to skip it, and prints accounts. |
| `src` | The command-line program: reads the file row by row, counts skipped rows by reason, reports errors. |
| `crates/server` | Optional. Takes transactions from thousands of connections at once. |
| `crates/simulator`, `web` | Optional. The same engine on a [page in the browser](web/README.md). |

`docs/architecture.html` is an interactive page. It plays payments step by step, shows what keeps the balances right when many clients send at once, and explains these parts. Download it and open it in a browser.

`cargo build` and `cargo run` leave the optional parts out, so the main program does not depend on them.

## Assumptions

Five business rules could reasonably have gone another way. [DECISIONS.md](DECISIONS.md) gives the reason and the trade-off for each, and for seven choices in the server. In short: only deposits can be disputed, a dispute may push available funds below zero, a locked account refuses deposits and withdrawals but still takes disputes, resolves and chargebacks on its earlier deposits, also new disputes, a resolved deposit can be disputed again, and the client on a dispute must own the deposit.

Smaller ones:

- Transaction ids are unique. A repeated deposit id is refused. A repeated withdrawal id is not noticed, because the program does not store withdrawals. The server does notice it.
- An amount is greater than zero and has at most four decimal places. `1.50000` is accepted as 1.5. `1.00001` is skipped, not rounded.
- A valid deposit or withdrawal opens an account for a new client even if it is then refused. A dispute, resolve or chargeback never does.
- An amount on a dispute, resolve or chargeback is ignored.
- The columns are in the order `type, client, tx, amount`. Capital letters are accepted, and so are extra commas at the end of a line, also in the header.
- A line has at most 1,024 bytes. A longer one is skipped, or stops the run if it is the header.
- A field may have quotes around it, as in `"deposit","1","1","5.0"`. A row with a stray quote or a comma inside quotes is skipped, and the rows after it still count.
- The server is stricter: it accepts no quotes and no capital letters.

## How I know it is correct

1. **Types rule mistakes out.** An `Amount` can only be made by parsing a valid one. A dispute has no amount field to misuse. The total is calculated from available and held, so the three cannot disagree.
2. **Unit tests cover every rule** and every reason to refuse a transaction, and check that a refusal leaves balances, locks and deposits untouched.
3. **Fixtures run through the real program.** `tests/fixtures` holds sample inputs with their expected output: disputes, odd spacing, and bad rows in the middle of a file. `tests/cli.rs` also covers Windows line endings, exit codes and failed reads and writes.
4. **The server is tested over real connections.** `crates/server/tests` sends mixed payments on many connections at once and expects the accounts that one engine gives. It also kills the program in the middle of a flood of payments, starts it again, and checks that nothing confirmed is missing. A disk that is slow must not stop the server, and one that hangs must.
5. **Real use is played through.** Three servers, each with its own database, take payments from many clients at once: ordinary ones, disputes, fraud and broken software. Clients lose their connections, servers are killed and restarted in the middle, and hostile senders and one that never pauses join in. Every client's answers and final balance must match values written down without the engine.

During development the program was also compared with separately written models on thousands of random files. Every balance matched. Those scripts are not part of the repository.

`cargo test` runs the tests of the main program. `cargo test --workspace` adds the server and the simulator, and needs a C compiler for SQLite.

### Checked by hand

These checks were run during development, but no test repeats them:

- **A panic while a payment is half done.** With a panic built in on purpose, between applying a payment and recording it, the server ended at once and started again with the right balance. The server does not compile without the setting that this depends on.
- **No deadlock.** A changed copy that ends as soon as one thread takes a second lock passed the server's tests and 500,000 rows on 5,000 connections.
- **A disk that fails and then hangs.** Tests cover the parts. With simulated faults, the whole server ended with `E008` after about 32 seconds.
- **Size.** 3 million rows gave the same accounts before and after the latest changes. 500,000 rows on 10,000 connections gave the exact total, and the slowest answer took 74 ms.
- **The page.** Its three examples were played through in a browser.

Not tested: a real power cut, a disk that is really broken, and the server on Windows.

## Errors

A bad row never stops the run. It is skipped, and standard error gets one line per reason with a count and the first place to look. Records are counted from the first row after the header, without blank lines.

| Code | The row was skipped because |
|---|---|
| R001 | its type, client or transaction id is not valid, it has extra values, or it is too long |
| R002 | its amount is missing, not positive, too precise or too large |
| R003 | the available funds are too low |
| R004 | the account is locked |
| R005 | a transaction with this id was already applied |
| R006 | the client has no deposit with this id |
| R007 | the deposit is not in the state this step needs |
| R008 | a balance would become too large to store exactly |

A fatal error stops the run before any account is printed, unless printing itself is what failed.

| Code | Meaning | Exit code |
|---|---|---|
| E001 | not exactly one argument | 2 |
| E002 | the input cannot be read | 1 |
| E003 | the header is not the expected one | 1 |
| E004 | the output cannot be written | 1 |

The programs never write amounts, balances, ids or file names to standard error. Lints allow each program to log in one place only. The tests that run a program compare what it logs with the list in [tests/log](tests/log/mod.rs), so an unknown message fails the build when a test causes it. The build also checks the dependencies for known vulnerabilities. Cargo itself prints the command it runs, unless you use `cargo run -q`. The types that hold money or ids cannot be printed for debugging outside tests.

There is no `unsafe` code. Lints reject `unwrap`, `expect`, `panic!`, indexing and unchecked arithmetic outside tests, with two explained exceptions.

## Memory and speed

Rows are streamed, so the file is never held in memory. What grows is the record of accepted deposits, because any of them may still be disputed: about 42 bytes each at 10 million deposits. The record is split into many small tables, because a table that grows moves everything it holds, and one transaction would have to wait for it. There can be at most 65,536 accounts. Three million rows, half of them deposits, take a few seconds and about 80 MB on a 4-core machine with `cargo run`.

Known limits:

- Four billion deposits would not fit in memory. That needs a store on disk, or a time limit on disputes.
- A file cut off in the middle of its last row can still look valid. The server does not have this problem, because it only applies rows that end with a line break.

## Many connections at once

The main program is not asynchronous. It reads one file in order and never waits for several things at once, so an async runtime would add a dependency and no speed.

A server does wait, mostly for the network, so `crates/server` uses tokio. Every connection gets its own light task, and all of them share one set of accounts.

```sh
cargo run --release -p server -- 127.0.0.1:7878 payments.db > accounts.csv
```

- **Concurrent.** Accounts are split by client into 16 parts, each behind its own lock. A lock is held only while one transaction is calculated, never while waiting for the network.
- **Reliable.** Every row is answered, so a sender knows how far it got. If a sender waits for each answer, a row it sends again after a lost connection never counts twice, because the server refuses what is left on a client's older connection. The [server README](crates/server/README.md#protocol) says how to send again safely. When the server stops, senders get a few seconds to read their last answers.
- **Audited.** Every answered row, also a refused one, is recorded with its time and connection. The database refuses `UPDATE` and `DELETE` on these records.
- **Durable.** A row is answered only after it is saved in a SQLite database. After a crash or a power cut, the server starts with every payment it had confirmed.
- **Protected.** The number of connections, the length of a line and the time a sender may take are limited, so one bad connection cannot hold up the rest. Each address and each client also has a rate. When one machine sent as fast as it could on 900 connections, 900 other clients needed 1.8 seconds for their payments instead of 1.6. Without the limits it was 7.

| Connections at once | Rows applied | Time | Median answer | 99% answered within |
|---|---|---|---|---|
| 1,000 | 1,000,000 | 5.7 s | 5 ms | 11 ms |
| 5,000 | 1,000,000 | 6.2 s | 28 ms | 63 ms |
| 10,000 | 500,000 | 3.3 s | 54 ms | 113 ms |

Each sender waited for an answer before sending its next row. All totals were exact, and memory stayed below 80 MB. This was one run each, with the senders on the same 4-core machine. The times depend on how fast its disk confirms a write; a small write and sync took about 0.1 ms on this one. [crates/server](crates/server/README.md) describes the protocol, the limits and how to repeat the measurement.

[LEFT_OUT.md](LEFT_OUT.md) says what the server does not have on purpose, such as a standby server, a login and encryption, and what it would take to add it.

## Use of AI

This project was built with AI assistance. Claude, directed by me, planned the work, wrote the code, tests and documentation, and reviewed them for security, privacy, data integrity, reliability, availability, scalability and maintainability. I chose the technology and scope and decided the business rules. The record of prompts and outputs is supplied with the submission.
