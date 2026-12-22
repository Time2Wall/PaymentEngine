//! Reads transactions from a CSV file and prints the resulting accounts as CSV.
//!
//! Standard output carries only the accounts. Standard error carries error codes
//! and counts, never an amount, a balance or an id.

mod error;
mod input;
mod output;
mod report;

use std::{
    env,
    fs::File,
    io::{self, Write},
    process::ExitCode,
};

use engine::Engine;

use crate::{
    error::{FatalError, RowError},
    report::Report,
};

fn main() -> ExitCode {
    // A closed standard error must not turn a good run into a failed one, so
    // problems with writing to it are ignored here and below.
    match run() {
        Ok(report) => {
            write!(io::stderr(), "{report}").ok();
            ExitCode::SUCCESS
        }
        Err(error) => {
            writeln!(io::stderr(), "{}: {error}", error.code()).ok();
            error.exit_code()
        }
    }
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

    match output::write_accounts(io::stdout().lock(), &engine) {
        // The reader closed the pipe because it has seen enough, as `head` does.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(report),
        Err(error) => Err(FatalError::Output(error.kind())),
        Ok(()) => Ok(report),
    }
}
