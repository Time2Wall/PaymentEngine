# Payments engine

Reads a CSV file of transactions, applies them to client accounts in order, and prints the resulting balances as CSV.

```sh
cargo run -- transactions.csv > accounts.csv
```

Rust 1.100.1 is pinned in `rust-toolchain.toml`, and `rustup` installs it on the first build. To try the program on sample data, use a file from `tests/fixtures`:

```sh
cargo run -- tests/fixtures/disputes.csv
```

## How it is built

| Part | Job |
|---|---|
| `crates/engine` | The rules of money. A library with no input or output, so it can be tested and reused on its own. |
| `src/input.rs` | Turns one CSV row at a time into a `Transaction`, or a reason to skip it. |
| `src/output.rs` | Prints the accounts, ordered by client, with four decimal places. |
| `src/report.rs`, `src/error.rs` | Count skipped rows by reason, and define the error codes. |

`docs/architecture.html` is an interactive diagram of these parts. Download it and open it in a browser.

An optional [simulator page](web/README.md) runs the same engine in a browser. It is not part of the default build.

## Assumptions

Five business rules could reasonably have gone another way. [DECISIONS.md](DECISIONS.md) gives the reason and the trade-off for each. In short: only deposits can be disputed, a dispute may push available funds below zero, a locked account refuses deposits and withdrawals but still settles its disputes, a resolved deposit can be disputed again, and the client on a dispute must own the deposit.

Smaller ones:

- Transaction ids are unique. A repeated deposit id is refused. A repeated withdrawal id is not noticed, because withdrawals are not stored.
- An amount is greater than zero and has at most four decimal places. `1.50000` is accepted as 1.5. `1.00001` is skipped, not rounded.
- A valid deposit or withdrawal opens an account for a new client even if it is then refused. A dispute, resolve or chargeback never does.
- An amount on a dispute, resolve or chargeback is ignored.
- Column names and transaction types are lower case, and the columns are in the order `type, client, tx, amount`.
- Quoted fields are not supported. No field needs quotes, and with them enabled one stray quote would swallow the rest of the file.

## How I know it is correct

1. **Types rule mistakes out.** An `Amount` can only be made by parsing a valid one. A dispute has no amount field to misuse. The total is calculated from available and held, so the three cannot disagree.
2. **Unit tests cover every rule** and every reason to refuse a transaction, and check that a refusal leaves balances, locks and deposits untouched.
3. **Fixtures run through the real program.** `tests/fixtures` holds sample inputs with their expected output: disputes, odd spacing, and bad rows in the middle of a file. `tests/cli.rs` also covers Windows line endings, exit codes and failed reads and writes.

During development the program was also compared with separately written models on thousands of random files. Every balance matched. Those scripts are not part of the repository.

```sh
cargo test
```

## Errors

A bad row never stops the run. It is skipped, and standard error gets one line per reason with a count and the first place to look. Records are counted from the first row after the header, without blank lines.

| Code | The row was skipped because |
|---|---|
| R001 | its type, client or transaction id is not valid, or it has extra values |
| R002 | its amount is missing, not positive, too precise or too large |
| R003 | the available funds are too low |
| R004 | the account is locked |
| R005 | a deposit with this id already exists |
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

Standard error never contains amounts, balances, ids or file names, and a test checks this. The types that hold money or ids cannot be printed for debugging outside tests.

There is no `unsafe` code. Lints reject `unwrap`, `expect`, `panic!`, indexing and unchecked arithmetic outside tests.

## Memory and speed

Rows are streamed, so the file is never held in memory. What grows is the record of accepted deposits, because any of them may still be disputed: about 42 bytes each at 10 million deposits, with a short peak of about 62 bytes while the table grows. There can be at most 65,536 accounts. Three million mixed rows take about six seconds and 81 MB on a shared 4-core machine with `cargo run`.

**Why there is no async runtime.** The program reads one file in order, and each row may depend on the ones before it. It never waits for several things at once, so tokio would add a dependency and no speed.

**In a server with thousands of connections** that changes, because most of the time goes into waiting for the network. There I would use tokio:

- One task per connection reads and parses rows, and sends each transaction to a worker chosen by client id.
- Each worker owns one engine and receives through a bounded channel. When a worker falls behind, its senders wait instead of filling memory.
- The engine stays as it is. `apply` only calculates and never waits, so it does not need to be async.

No locks are needed, because a dispute must name the owner of the deposit and therefore never leaves its worker. The gap to close is that a repeated deposit id would only be noticed within one worker.

Known limits:

- Four billion deposits would not fit in memory. That needs a store on disk, or a time limit on disputes.
- A single line has no length limit. A server should set one.
- A file cut off in the middle of its last row can still look valid. A sender should supply a row count or checksum.

## Use of AI

This project was built with AI assistance. Claude, directed by me, planned the work, wrote the code, tests and documentation, and reviewed them for security, privacy, data integrity, reliability and maintainability. I chose the technology and scope and decided the business rules. The record of prompts and outputs is supplied with the submission.
