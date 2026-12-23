//! Reads transactions from a CSV file and prints the resulting accounts as CSV.
//!
//! Standard output carries only the accounts. Standard error carries error codes
//! and counts, never an amount, a balance or an id.

mod error;
mod input;
mod lines;
mod report;

use std::{
    env,
    fs::File,
    io::{self, Write},
    process::ExitCode,
};

use engine::Engine;
use wire::RowError;

use crate::{error::FatalError, report::Report};

fn main() -> ExitCode {
    let (log, status) = match run() {
        Ok(report) => (report.to_string(), ExitCode::SUCCESS),
        Err(error) => (format!("{}: {error}\n", error.code()), error.exit_code()),
    };
    // A closed standard error must not turn a good run into a failed one.
    #[expect(clippy::disallowed_methods, reason = "the only place that logs")]
    io::stderr().write_all(log.as_bytes()).ok();
    status
}

fn run() -> Result<Report, FatalError> {
    let mut arguments = env::args_os().skip(1);
    let (Some(path), None) = (arguments.next(), arguments.next()) else {
        return Err(FatalError::Usage);
    };
    let file = File::open(path).map_err(|error| FatalError::Input(error.kind()))?;

    let mut engine = Engine::default();
    let mut report = Report::default();
    for row in input::transactions(file)? {
        let outcome =
            row?.and_then(|transaction| engine.apply(transaction).map_err(RowError::from));
        report.record(outcome);
    }

    match wire::write_accounts(io::stdout().lock(), engine.accounts()) {
        // The reader closed the pipe because it has seen enough, as `head` does.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(report),
        Err(error) => Err(FatalError::Output(error.kind())),
        Ok(()) => Ok(report),
    }
}
