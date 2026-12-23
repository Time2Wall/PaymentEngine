//! Turns CSV rows into transactions, one at a time.

use std::io::Read;

use csv::{ErrorKind, ReaderBuilder, Trim};
use engine::Transaction;
use wire::RowError;

use crate::{error::FatalError, lines::Lines};

/// Streams the transactions in `input`.
///
/// The outer error of an item ends the run, the inner one only skips a row.
pub fn transactions(
    input: impl Read,
) -> Result<impl Iterator<Item = Result<Result<Transaction, RowError>, FatalError>>, FatalError> {
    let mut reader = ReaderBuilder::new()
        .trim(Trim::Headers)
        // Disputes may leave out the last comma.
        .flexible(true)
        // `unquoted` handles quotes. Here, one stray quote would swallow the rest of
        // the file as a single field.
        .quoting(false)
        .from_reader(Lines::new(input));

    let header_matches = match reader.headers() {
        Ok(header) => {
            let mut names = header.iter().map(unquoted);
            // Like a row, the header may end with extra commas.
            names.by_ref().take(wire::HEADER.len()).eq(wire::HEADER) && names.all(str::is_empty)
        }
        Err(error) => match error.into_kind() {
            ErrorKind::Io(error) => return Err(FatalError::Input(error.kind())),
            _ => false,
        },
    };
    if !header_matches {
        return Err(FatalError::Header);
    }

    Ok(reader.into_records().map(|record| match record {
        Ok(record) => Ok(wire::parse_row(record.iter().map(unquoted))),
        Err(error) => match error.into_kind() {
            ErrorKind::Io(error) => Err(FatalError::Input(error.kind())),
            // The only other failure left is a row that is not UTF-8, or was too long.
            _ => Ok(Err(RowError::Unreadable)),
        },
    }))
}

/// Removes one pair of quotes around a field. A quote without its partner stays, so
/// the row is refused.
fn unquoted(field: &str) -> &str {
    let field = field.trim();
    field
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(field)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read};

    use super::*;

    /// Fails on every read, like a disk that goes away.
    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    #[test]
    fn a_read_error_after_some_rows_ends_the_run() {
        let start = "type,client,tx,amount\ndeposit,1,1,5\n".as_bytes();
        let mut rows = transactions(start.chain(Broken)).ok().unwrap();
        assert!(matches!(rows.next(), Some(Ok(Ok(_)))));
        assert!(matches!(
            rows.next(),
            Some(Err(FatalError::Input(io::ErrorKind::TimedOut)))
        ));
    }
}
