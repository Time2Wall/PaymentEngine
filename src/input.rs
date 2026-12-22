//! Turns CSV rows into transactions, one at a time.

use std::io::Read;

use csv::{ErrorKind, ReaderBuilder, StringRecord, Trim};
use engine::{Amount, ClientId, Transaction, TxId};

use crate::error::{FatalError, RowError};

const HEADER: [&str; 4] = ["type", "client", "tx", "amount"];

/// Streams the transactions in `input`.
///
/// The outer error of an item ends the run, the inner one only skips a row.
pub fn transactions(
    input: impl Read,
) -> Result<impl Iterator<Item = Result<Result<Transaction, RowError>, FatalError>>, FatalError> {
    let mut reader = ReaderBuilder::new()
        .trim(Trim::All)
        // Disputes may leave out the last comma.
        .flexible(true)
        // No field needs quotes. With them on, one stray quote would swallow the
        // rest of the file as a single field.
        .quoting(false)
        .from_reader(input);

    let header_matches = match reader.headers() {
        Ok(header) => header == HEADER.as_slice(),
        Err(error) => match error.into_kind() {
            ErrorKind::Io(error) => return Err(FatalError::Input(error.kind())),
            _ => false,
        },
    };
    if !header_matches {
        return Err(FatalError::Header);
    }

    Ok(reader.into_records().map(|record| match record {
        Ok(record) => Ok(parse(&record)),
        Err(error) => match error.into_kind() {
            ErrorKind::Io(error) => Err(FatalError::Input(error.kind())),
            // The only other failure left is a row that is not UTF-8.
            _ => Ok(Err(RowError::Unreadable)),
        },
    }))
}

fn parse(record: &StringRecord) -> Result<Transaction, RowError> {
    // An extra value may be half of an amount, as in `1,000.00`.
    if record
        .iter()
        .skip(HEADER.len())
        .any(|extra| !extra.is_empty())
    {
        return Err(RowError::Unreadable);
    }
    let field = |index| record.get(index).unwrap_or_default();
    let client = ClientId(field(1).parse().map_err(|_| RowError::Unreadable)?);
    let tx = TxId(field(2).parse().map_err(|_| RowError::Unreadable)?);
    let amount = || field(3).parse::<Amount>();

    Ok(match field(0) {
        "deposit" => Transaction::Deposit {
            client,
            tx,
            amount: amount()?,
        },
        "withdrawal" => Transaction::Withdrawal {
            client,
            tx,
            amount: amount()?,
        },
        "dispute" => Transaction::Dispute { client, tx },
        "resolve" => Transaction::Resolve { client, tx },
        "chargeback" => Transaction::Chargeback { client, tx },
        _ => return Err(RowError::Unreadable),
    })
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
