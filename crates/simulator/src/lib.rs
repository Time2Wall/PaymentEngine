//! Exposes the engine to the page in `web`, as text in and text out.

use std::fmt::Write;

use engine::{ClientId, Engine, Rejection, Transaction, TxId};
use wasm_bindgen::prelude::wasm_bindgen;

/// One engine, driven by the page.
#[wasm_bindgen]
#[derive(Default)]
pub struct Simulator {
    engine: Engine,
}

#[wasm_bindgen]
impl Simulator {
    /// Starts with no accounts.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one row. Returns nothing, or the code and reason it was refused.
    pub fn apply(&mut self, kind: &str, client: &str, tx: &str, amount: &str) -> String {
        let Some(transaction) = parse(kind, client, tx, amount) else {
            return "R001: the row is not a valid transaction".to_owned();
        };
        match transaction.and_then(|transaction| self.engine.apply(transaction)) {
            Ok(()) => String::new(),
            Err(rejection) => format!("{}: {rejection}", rejection.code()),
        }
    }

    /// One line per account: client, available, held, total, locked.
    #[must_use]
    pub fn accounts(&self) -> String {
        self.engine
            .accounts()
            .fold(String::new(), |mut lines, (client, account)| {
                // Writing to a string cannot fail.
                writeln!(
                    lines,
                    "{},{:.4},{:.4},{:.4},{}",
                    client.0,
                    account.available(),
                    account.held(),
                    account.total(),
                    account.is_locked()
                )
                .ok();
                lines
            })
    }
}

/// `None` when the type or an id is not valid, as in the command-line program.
fn parse(
    kind: &str,
    client: &str,
    tx: &str,
    amount: &str,
) -> Option<Result<Transaction, Rejection>> {
    let client = ClientId(client.parse().ok()?);
    let tx = TxId(tx.parse().ok()?);
    let amount = amount.parse();
    Some(match kind {
        "deposit" => amount.map(|amount| Transaction::Deposit { client, tx, amount }),
        "withdrawal" => amount.map(|amount| Transaction::Withdrawal { client, tx, amount }),
        "dispute" => Ok(Transaction::Dispute { client, tx }),
        "resolve" => Ok(Transaction::Resolve { client, tx }),
        "chargeback" => Ok(Transaction::Chargeback { client, tx }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_go_through_the_engine() {
        let mut simulator = Simulator::new();
        for (row, result) in [
            (["deposit", "1", "1", "100"], ""),
            (["withdrawal", "1", "2", "80"], ""),
            (["dispute", "1", "1", ""], ""),
            (["chargeback", "1", "1", ""], ""),
            (["deposit", "1", "3", "5"], "R004: the account is locked"),
            (
                ["transfer", "1", "4", "5"],
                "R001: the row is not a valid transaction",
            ),
        ] {
            let [kind, client, tx, amount] = row;
            assert_eq!(simulator.apply(kind, client, tx, amount), result, "{row:?}");
        }
        assert_eq!(simulator.accounts(), "1,-80.0000,0.0000,-80.0000,true\n");
    }
}
