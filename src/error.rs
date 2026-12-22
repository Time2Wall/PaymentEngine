//! What can go wrong, with a stable code for each case.

use std::{io, process::ExitCode};

use engine::Rejection;
use thiserror::Error;

/// Why one row was skipped. The run continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Error)]
pub enum RowError {
    /// The row has no known type, or its client, transaction or shape is wrong.
    #[error("the row is not a valid transaction")]
    Unreadable,
    /// The row is well formed, but the engine refused it.
    #[error(transparent)]
    Rejected(#[from] Rejection),
}

impl RowError {
    /// A stable identifier for reports.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unreadable => "R001",
            Self::Rejected(rejection) => rejection.code(),
        }
    }
}

/// Why the whole run stopped. Nothing was written to standard output, unless
/// writing itself failed.
///
/// Only the kind of an I/O error is kept. Its text could repeat input.
#[derive(Debug, Error)]
pub enum FatalError {
    /// The program was not given exactly one argument.
    #[error("expected one argument, the path of a CSV file")]
    Usage,
    /// The input file cannot be opened or read.
    #[error("the input file cannot be read: {0}")]
    Input(io::ErrorKind),
    /// The input does not start with the expected column names.
    #[error("the first line must be: type, client, tx, amount")]
    Header,
    /// The accounts cannot be written.
    #[error("the output cannot be written: {0}")]
    Output(io::ErrorKind),
}

impl FatalError {
    /// A stable identifier for the message.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Usage => "E001",
            Self::Input(_) => "E002",
            Self::Header => "E003",
            Self::Output(_) => "E004",
        }
    }

    /// 2 for wrong usage, as is customary, and 1 for everything else.
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Usage => ExitCode::from(2),
            _ => ExitCode::FAILURE,
        }
    }
}
