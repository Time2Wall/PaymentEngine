//! The text form of transactions and accounts, shared by every program that
//! drives the engine.

use std::io::{self, BufWriter, Write};

use engine::{Account, Amount, ClientId, Rejection, Transaction, TxId};
use thiserror::Error;

/// The column names that input starts with.
pub const HEADER: [&str; 4] = ["type", "client", "tx", "amount"];

/// Why one row was not applied. The rows after it still are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Error)]
pub enum RowError {
    /// The row has no known type, or its client, transaction or shape is wrong.
    #[error("the row is not a valid transaction")]
    Unreadable,
    /// The row is well formed, but its amount is not, or the engine refused it.
    #[error(transparent)]
    Rejected(#[from] Rejection),
}

impl RowError {
    /// A stable identifier for reports.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unreadable => "R001",
            Self::Rejected(rejection) => rejection.code(),
        }
    }
}

/// Reads one row, already split into fields. Spaces around fields are ignored.
///
/// # Errors
///
/// Returns the reason when the fields do not describe a transaction.
pub fn parse_row<'a>(fields: impl IntoIterator<Item = &'a str>) -> Result<Transaction, RowError> {
    let mut fields = fields.into_iter().map(str::trim);
    let mut next = || fields.next().unwrap_or_default();
    let (kind, client, tx, amount) = (next(), next(), next(), next());
    // An extra value may be half of an amount, as in `1,000.00`.
    if fields.any(|extra| !extra.is_empty()) {
        return Err(RowError::Unreadable);
    }

    let client = ClientId(client.parse().map_err(|_| RowError::Unreadable)?);
    let tx = TxId(tx.parse().map_err(|_| RowError::Unreadable)?);
    let amount = || amount.parse::<Amount>();
    Ok(match kind {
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

/// Writes a header and one row per account, with four decimal places.
///
/// Every field is a number or a boolean, so nothing ever needs escaping.
///
/// # Errors
///
/// Returns the error when `output` cannot be written.
pub fn write_accounts(
    output: impl Write,
    accounts: impl IntoIterator<Item = (ClientId, Account)>,
) -> io::Result<()> {
    let mut output = BufWriter::new(output);
    writeln!(output, "client,available,held,total,locked")?;
    for (client, account) in accounts {
        writeln!(
            output,
            "{},{:.4},{:.4},{:.4},{}",
            client.0,
            account.available(),
            account.held(),
            account.total(),
            account.is_locked()
        )?;
    }
    // Dropping the buffer would hide a failed write.
    output.flush()
}

#[cfg(test)]
mod tests {
    use engine::Engine;

    use super::*;

    fn outcome(line: &str) -> &'static str {
        parse_row(line.split(',')).map_or_else(RowError::code, |_| "ok")
    }

    #[test]
    fn every_type_is_read_with_or_without_an_amount_column() {
        for line in [
            "deposit,1,2,3.5",
            "withdrawal,65535,4294967295,0.0001",
            " deposit , 1 ,\t2 , 3 ",
            "deposit,1,2,3,",
            "dispute,1,2",
            "resolve,1,2,",
            "chargeback,1,2,ignored",
        ] {
            assert_eq!(outcome(line), "ok", "{line}");
        }
    }

    #[test]
    fn broken_rows_are_refused_with_the_right_code() {
        for (line, code) in [
            ("", "R001"),
            ("Deposit,1,2,3", "R001"),
            ("transfer,1,2,3", "R001"),
            ("deposit,65536,2,3", "R001"),
            ("deposit,-1,2,3", "R001"),
            ("deposit,1,4294967296,3", "R001"),
            ("deposit,1,2.0,3", "R001"),
            ("deposit,1,,3", "R001"),
            ("deposit,1,2,1,000.00", "R001"),
            ("deposit,1,2", "R002"),
            ("withdrawal,1,2,", "R002"),
            ("deposit,1,2,-3", "R002"),
            ("deposit,1,2,0.00001", "R002"),
        ] {
            assert_eq!(outcome(line), code, "{line}");
        }
    }

    #[test]
    fn accounts_are_written_with_four_decimal_places() {
        let mut engine = Engine::default();
        for line in ["deposit,2,1,1.5", "deposit,1,2,7", "dispute,1,2"] {
            engine.apply(parse_row(line.split(',')).unwrap()).unwrap();
        }
        let mut csv = Vec::new();
        write_accounts(&mut csv, engine.accounts()).unwrap();
        assert_eq!(
            String::from_utf8(csv).unwrap(),
            "client,available,held,total,locked\n1,0.0000,7.0000,7.0000,false\n2,1.5000,0.0000,1.5000,false\n"
        );
    }

    #[test]
    fn a_failed_write_is_reported() {
        let full: &mut [u8] = &mut [0; 10];
        assert!(write_accounts(full, []).is_err());
    }
}
